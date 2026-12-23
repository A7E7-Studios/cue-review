//! Keeps an Android or Quest take recording across USB drops.
//!
//! scrcpy ends when its device drops off USB. A [`DeviceLink`] watches the
//! running scrcpy and, once it has lost its device or ended, asks ADB about
//! the device until it is back, then starts scrcpy again into the next
//! segment (`native-video.<n>.mkv`, `capture.<n>.log`), until the take stops.
//! A Quest's scrcpy that runs but delivers no frame for [`STALL`] is ended and
//! started again the same way (on Windows, where scrcpy logs its frame rate
//! every second). Each segment is anchored on the take's clock by its first decoded frame,
//! like the first one, and knows when its device was lost. [`join`] lays the
//! segments on that clock, black while the device was gone, as one recording
//! that [`crate::capture`] then finalizes unchanged.
use crate::{capture, deps, touch};
use std::{
    fs,
    io::{Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    process::Child,
    sync::{atomic::AtomicBool, atomic::Ordering, Arc, Condvar, Mutex},
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

/// How often the link looks at scrcpy, and how long it waits between asking
/// ADB whether the device is back.
const WATCH: Duration = Duration::from_millis(200);
const RETRY: Duration = Duration::from_secs(1);
/// How long a Quest's running scrcpy may deliver no frame before it counts as
/// lost. A Quest draws every frame anew while it is worn. A phone draws only
/// what changes, so a still screen sends nothing and is no stall.
pub(crate) const STALL: Duration = Duration::from_secs(5);
/// A scrcpy that recorded this long worked; one that did not counts as failed.
const STEADY: Duration = Duration::from_secs(15);
/// The longest wait between starts of a scrcpy that keeps failing on a device
/// ADB sees, such as a headset asleep.
const LONGEST_WAIT: Duration = Duration::from_secs(10);
/// How many segments' audio one FFmpeg command mixes.
const MIX_BATCH: usize = 50;
/// A segment that holds no video is at most this large.
pub(crate) const STUB_BYTES: u64 = 1024 * 1024;

/// One recorded stretch of device video.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Segment {
    pub input: PathBuf,
    /// When its first frame was decoded, in seconds on the take's clock.
    pub delay: f64,
    /// Its first frame's size.
    pub canvas: Option<(u32, u32)>,
    /// Until when its device was there, in seconds on the take's clock, when
    /// that can be later than its last frame: a phone sends frames only when
    /// its screen changes. `None` for a Quest, which was lost with its last
    /// frame, and for a segment that recorded until Stop.
    pub lost: Option<f64>,
}

/// A running scrcpy.
pub(crate) struct Running {
    pub child: Child,
    pub window_title: Option<String>,
    /// Its log, where it names its device, says that it disconnected and,
    /// with `--print-fps`, counts its frames every second.
    pub log: Option<PathBuf>,
}

/// Starts and stops the device's capture; [`ScrcpyLauncher`] in the app.
pub(crate) trait Launcher: Send + 'static {
    /// Whether ADB sees the device, ready for scrcpy, giving up when `cancel`
    /// is set.
    fn ready(&mut self, cancel: &AtomicBool) -> bool;
    /// Starts segment `index` and waits for its first frame, giving up when
    /// `cancel` is set.
    fn launch(&mut self, index: usize, cancel: &AtomicBool) -> Result<(Segment, Running), String>;
    /// Stops a running segment so its file is complete.
    fn stop(&mut self, running: Running) -> Result<(), String>;
}

struct State {
    running: Option<Running>,
    /// When the running scrcpy's first frame came.
    started: Instant,
    /// What the running scrcpy's log says.
    log: Log,
    segments: Vec<Segment>,
    /// While no scrcpy runs: when the device's last frame came.
    lost: Option<Instant>,
}
struct Shared {
    /// When the take's clock starts.
    epoch: Instant,
    state: Mutex<State>,
    stop: AtomicBool,
    wake: Condvar,
    stall: Duration,
}
impl Shared {
    /// Notes that the running scrcpy's device is lost, as seen at `now`, and
    /// gives when it was.
    fn lose(&self, state: &mut State, now: Instant) -> Instant {
        let lost = state.log.lost(now);
        state.lost = Some(lost);
        if let Some(segment) = state.segments.last_mut().filter(|_| !state.log.quest) {
            segment.lost = Some(lost.saturating_duration_since(self.epoch).as_secs_f64());
        }
        lost
    }
}

/// Follows a running scrcpy's log, to tell when its device was lost: from its
/// `WARN: Device disconnected`, about 2 s before it ends, and for a Quest from
/// the `INFO: <n> fps` lines that `--print-fps` adds every second. Outside
/// Windows the log is buffered, and shows only once scrcpy has ended.
struct Log {
    path: Option<PathBuf>,
    /// How much of the log has been read, up to its last whole line.
    read: u64,
    /// Whether scrcpy says that it lost its device.
    disconnected: bool,
    /// Whether the log names a Quest; no other device's frames are judged.
    quest: bool,
    /// Whether scrcpy reports a Quest's frames; until it does, no stall is
    /// judged.
    reporting: bool,
    last: Instant,
}
impl Log {
    fn new(path: Option<PathBuf>, now: Instant) -> Self {
        Self {
            path,
            read: 0,
            disconnected: false,
            quest: false,
            reporting: false,
            last: now,
        }
    }
    /// Reads the lines logged since the last call; `now` is their time.
    fn update(&mut self, now: Instant) {
        let Some(path) = self.path.as_ref() else {
            return;
        };
        let Ok(mut file) = fs::File::open(path) else {
            return;
        };
        let mut text = Vec::new();
        if file.seek(SeekFrom::Start(self.read)).is_err() || file.read_to_end(&mut text).is_err() {
            return;
        }
        let Some(end) = text.iter().rposition(|byte| *byte == b'\n') else {
            return;
        };
        self.read += end as u64 + 1;
        for line in String::from_utf8_lossy(&text[..end]).lines() {
            // scrcpy names its device before the first frame.
            if line.trim() == "WARN: Device disconnected" {
                self.disconnected = true;
            } else if let Some(device) = line.trim().strip_prefix("[server] INFO: Device: ") {
                self.quest = touch::is_quest(device);
            } else if let Some(frames) = fps_frames(line).filter(|_| self.quest) {
                self.reporting = true;
                if frames > 0 {
                    self.last = now;
                }
            }
        }
    }
    fn stalled(&self, now: Instant, stall: Duration) -> bool {
        self.reporting && now.duration_since(self.last) >= stall
    }
    /// When the last frame came, as far as is known at `now`.
    fn lost(&self, now: Instant) -> Instant {
        if self.reporting {
            self.last
        } else {
            now
        }
    }
}
/// The frames, rendered and skipped, that scrcpy's `INFO: 30 fps` or
/// `INFO: 0 fps (+2 frames skipped)` line counts; `None` for any other line.
fn fps_frames(line: &str) -> Option<u32> {
    let (rendered, rest) = line.trim().strip_prefix("INFO: ")?.split_once(" fps")?;
    let rendered = rendered.parse::<u32>().ok()?;
    let skipped = match rest.trim() {
        "" => 0,
        rest => rest
            .strip_prefix("(+")?
            .strip_suffix(" frames skipped)")?
            .parse::<u32>()
            .ok()?,
    };
    Some(rendered.saturating_add(skipped))
}

/// What a stopped link recorded.
pub(crate) struct Recorded {
    pub segments: Vec<Segment>,
    /// Whether the device was recording when the take stopped.
    pub connected: bool,
    /// A segment that did not stop cleanly.
    pub failure: Option<String>,
}

pub(crate) struct DeviceLink {
    shared: Arc<Shared>,
    thread: Option<JoinHandle<Box<dyn Launcher>>>,
}

impl DeviceLink {
    /// Watches `running`, the first segment, already started by `launcher`,
    /// in a take whose clock starts at `epoch`.
    pub fn start(
        launcher: Box<dyn Launcher>,
        epoch: Instant,
        first: Segment,
        running: Running,
    ) -> Self {
        Self::watching(launcher, epoch, first, running, STALL)
    }
    /// [`DeviceLink::start`], with a Quest's scrcpy that delivers no frame for
    /// `stall` counted as lost.
    fn watching(
        mut launcher: Box<dyn Launcher>,
        epoch: Instant,
        first: Segment,
        running: Running,
        stall: Duration,
    ) -> Self {
        let shared = Arc::new(Shared {
            epoch,
            state: Mutex::new(State {
                started: Instant::now(),
                log: Log::new(running.log.clone(), Instant::now()),
                running: Some(running),
                segments: vec![first],
                lost: None,
            }),
            stop: AtomicBool::new(false),
            wake: Condvar::new(),
            stall,
        });
        let watched = shared.clone();
        let thread = thread::Builder::new()
            .name("device-link".into())
            .spawn(move || {
                watch(&watched, launcher.as_mut());
                launcher
            })
            .ok();
        Self { shared, thread }
    }
    /// The first segment's frame size: the take's canvas.
    pub fn first_canvas(&self) -> Option<(u32, u32)> {
        self.shared
            .state
            .lock()
            .ok()
            .and_then(|state| state.segments.first().and_then(|segment| segment.canvas))
    }
    /// Whether the device is being recorded now.
    pub fn connected(&self) -> bool {
        self.shared
            .state
            .lock()
            .map(|state| state.running.is_some())
            .unwrap_or(false)
    }
    /// While the device is not being recorded: when its last frame came.
    pub fn lost_since(&self) -> Option<Instant> {
        self.shared
            .state
            .lock()
            .ok()
            .and_then(|state| state.running.is_none().then_some(state.lost).flatten())
    }
    pub fn stop(mut self) -> Recorded {
        self.shared.stop.store(true, Ordering::SeqCst);
        self.shared.wake.notify_all();
        let launcher = self.thread.take().and_then(|thread| thread.join().ok());
        let mut state = self
            .shared
            .state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        let stopping = Instant::now();
        let mut connected = false;
        let mut failure = None;
        if let Some(mut running) = state.running.take() {
            // The device may have dropped since the thread last looked.
            let ended = !matches!(running.child.try_wait(), Ok(None));
            let stopped = match launcher {
                Some(mut launcher) => launcher.stop(running),
                None => {
                    let _ = running.child.kill();
                    let _ = running.child.wait();
                    Err("Device capture did not close cleanly; original tracks retained for recovery"
                        .into())
                }
            };
            // Or drop while it stops. A scrcpy without its device ends as it
            // likes, which fails no take.
            state.log.update(stopping);
            connected = !ended && !state.log.disconnected;
            if connected {
                failure = stopped.err();
            } else {
                self.shared.lose(&mut state, stopping);
            }
        }
        Recorded {
            segments: std::mem::take(&mut state.segments),
            connected,
            failure,
        }
    }
}
impl Drop for DeviceLink {
    fn drop(&mut self) {
        if self.thread.is_some() {
            let link = DeviceLink {
                shared: self.shared.clone(),
                thread: self.thread.take(),
            };
            let _ = link.stop();
        }
    }
}

/// How long to wait before starting scrcpy again after `failed` starts in a
/// row that recorded nothing, or not for [`STEADY`]: not at all after the
/// first, so a drop costs nothing, then longer each time.
fn retry_wait(failed: u32) -> Duration {
    match failed {
        0 | 1 => Duration::ZERO,
        _ => (RETRY * 2u32.pow((failed - 2).min(8))).min(LONGEST_WAIT),
    }
}

fn watch(shared: &Shared, launcher: &mut dyn Launcher) {
    let mut next_try = Instant::now();
    let mut failed = 0;
    loop {
        let index = {
            let state = shared.state.lock().unwrap_or_else(|p| p.into_inner());
            let (mut state, _) = shared
                .wake
                .wait_timeout_while(state, WATCH, |_| !shared.stop.load(Ordering::SeqCst))
                .unwrap_or_else(|p| p.into_inner());
            if shared.stop.load(Ordering::SeqCst) {
                return;
            }
            let now = Instant::now();
            if let Some(mut running) = state.running.take() {
                // scrcpy ended: the device dropped, or scrcpy failed. Or it
                // has just lost its device and is about to end. Or it
                // delivers no frames.
                let ended = !matches!(running.child.try_wait(), Ok(None));
                state.log.update(now);
                if !ended && !state.log.disconnected && !state.log.stalled(now, shared.stall) {
                    state.running = Some(running);
                    continue;
                }
                let lost = shared.lose(&mut state, now);
                failed = if lost.saturating_duration_since(state.started) >= STEADY {
                    0
                } else {
                    failed + 1
                };
                next_try = now + retry_wait(failed);
                if !ended {
                    // Its file is complete once it has ended.
                    drop(state);
                    let _ = launcher.stop(running);
                    continue;
                }
            }
            if now < next_try {
                continue;
            }
            state.segments.len()
        };
        next_try = Instant::now() + RETRY;
        if !launcher.ready(&shared.stop) {
            // Gone from ADB: once it is back, it is worth a start at once.
            failed = 0;
            continue;
        }
        let Ok((segment, running)) = launcher.launch(index, &shared.stop) else {
            failed += 1;
            next_try = next_try.max(Instant::now() + retry_wait(failed));
            continue;
        };
        let mut state = shared.state.lock().unwrap_or_else(|p| p.into_inner());
        if shared.stop.load(Ordering::SeqCst) {
            // Stop came while it started: it belongs to no take.
            drop(state);
            let _ = launcher.stop(running);
            let _ = fs::remove_file(&segment.input);
            return;
        }
        state.segments.push(segment);
        state.started = Instant::now();
        state.log = Log::new(running.log.clone(), state.started);
        state.running = Some(running);
        state.lost = None;
    }
}

/// The real launcher: scrcpy on `serial`, through ADB.
pub(crate) struct ScrcpyLauncher {
    pub serial: String,
    pub folder: PathBuf,
    pub fps: u32,
    pub system_audio: bool,
    pub epoch: Instant,
}
impl ScrcpyLauncher {
    pub fn files(folder: &Path, index: usize) -> (PathBuf, PathBuf) {
        if index == 0 {
            (folder.join("native-video.mkv"), folder.join("capture.log"))
        } else {
            (
                folder.join(format!("native-video.{index}.mkv")),
                folder.join(format!("capture.{index}.log")),
            )
        }
    }
}
/// Whether ADB says the device is ready, through `adb`, which runs `adb -s
/// <serial>` with the given arguments for at most the given time and gives
/// its output.
fn device_ready(adb: impl FnOnce(&[&str], Duration) -> Option<String>) -> bool {
    adb(&["get-state"], capture::ADB_START).is_some_and(|state| state.trim() == "device")
}
/// Removes a segment that was started again and recorded nothing: it belongs
/// to no take. The first one stays, like every capture that fails to start.
fn discard_failed<T>(index: usize, input: &Path, started: Result<T, String>) -> Result<T, String> {
    if started.is_err() && index > 0 {
        let _ = fs::remove_file(input);
    }
    started
}
impl Launcher for ScrcpyLauncher {
    fn ready(&mut self, cancel: &AtomicBool) -> bool {
        device_ready(|args, timeout| {
            capture::adb(&self.serial, args, timeout, &|| {
                cancel.load(Ordering::SeqCst)
            })
            .ok()
            .filter(|output| output.status.success())
            .map(|output| String::from_utf8_lossy(&output.stdout).into_owned())
        })
    }
    fn launch(&mut self, index: usize, cancel: &AtomicBool) -> Result<(Segment, Running), String> {
        let (input, log) = Self::files(&self.folder, index);
        let started = capture::start_scrcpy(
            &self.serial,
            self.fps,
            self.system_audio,
            &input,
            &log,
            self.epoch,
            cancel,
        );
        discard_failed(index, &input, started)
    }
    fn stop(&mut self, running: Running) -> Result<(), String> {
        capture::stop_process(running.child, running.window_title, true)
    }
}

/// A stretch without device video, in seconds on the take's clock.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Gap {
    pub start: f64,
    pub end: f64,
}

/// A segment with video, ready to be joined.
#[derive(Clone, Debug, PartialEq)]
struct Clip {
    segment: Segment,
    /// Where its last frame ends on the take's clock.
    video_end: f64,
    /// Its frame sizes; more than one when the display turned.
    sizes: Vec<(u32, u32)>,
}
impl Clip {
    /// Until when the device was there: its last frame, or later when it was
    /// lost later (its screen stood still), but not past `next`.
    fn end(&self, next: f64) -> f64 {
        self.video_end
            .max(self.segment.lost.unwrap_or(0.0).min(next))
    }
}

/// What [`join`] made.
pub(crate) struct Joined {
    /// One recording of every segment on the take's clock, starting at
    /// `delay`.
    pub input: PathBuf,
    /// When the first segment's first frame came, in seconds on the take's
    /// clock, black from there when that segment holds no video.
    pub delay: f64,
    /// The segments it was made of.
    pub segments: Vec<Segment>,
    pub gaps: Vec<Gap>,
}

/// The joined recording's name; its parts are removed as it is made.
pub(crate) const JOINED: &str = "native-video.joined.mkv";

/// The segments that hold video. One whose device was lost before its first
/// frame was written holds none: its time belongs to the gap around it.
fn usable(segments: &[Segment], fps: u32) -> Result<Vec<Clip>, String> {
    let mut clips = Vec::new();
    for segment in segments {
        let Some(video_end) = capture::device_video_end(&segment.input, segment.delay, fps)? else {
            continue;
        };
        // A failed look is no empty segment: the join fails, and every
        // original is kept.
        let sizes = capture::device_frame_sizes(&segment.input)?;
        if !sizes.is_empty() {
            clips.push(Clip {
                segment: segment.clone(),
                video_end,
                sizes,
            });
        }
    }
    Ok(clips)
}

/// Where the segment after `index` starts, or `duration` when the device was
/// not back; `None` for the last one of a device that recorded until Stop.
fn next_start(clips: &[Clip], index: usize, connected: bool, duration: f64) -> Option<f64> {
    match clips.get(index + 1) {
        Some(next) => Some(next.segment.delay),
        None if connected => None,
        None => Some(duration),
    }
}

/// The gaps: from `start`, the first segment's first frame, when that segment
/// was left out; from each loss to the next segment's first frame; and from
/// the last one to `duration` when the device was not back.
fn gaps(clips: &[Clip], start: f64, connected: bool, duration: f64) -> Vec<Gap> {
    let mut gaps = Vec::new();
    if let Some(first) = clips.first().filter(|clip| clip.segment.delay > start) {
        gaps.push(Gap {
            start,
            end: first.segment.delay,
        });
    }
    for (index, clip) in clips.iter().enumerate() {
        let Some(next) = next_start(clips, index, connected, duration) else {
            continue;
        };
        let start = clip.end(next);
        if next > start {
            gaps.push(Gap { start, end: next });
        }
    }
    gaps
}

/// The filter that lays a clip into the joined recording: at `fps`, from its
/// first frame after `lead` seconds of black, its last frame held for as long
/// as the device was still there, then black, up to `next`.
fn clip_filter(clip: &Clip, lead: f64, next: Option<f64>, fps: u32) -> String {
    let mut filter = format!("setpts=PTS-STARTPTS,fps={fps}");
    if lead > 0.0 {
        filter.push_str(&format!(
            ",tpad=start_mode=add:start_duration={lead:.6}:color=black"
        ));
    }
    if let Some(next) = next {
        let held = clip.end(next) - clip.video_end;
        if held > 0.0 {
            filter.push_str(&format!(",tpad=stop_mode=clone:stop_duration={held:.6}"));
        }
        filter.push_str(&format!(
            ",tpad=stop_mode=add:stop_duration={:.6}:color=black",
            (next - clip.segment.delay).max(0.0)
        ));
    }
    filter
}

/// Joins a take's segments, as the docs of this module say.
pub(crate) fn join(
    folder: &Path,
    segments: &[Segment],
    connected: bool,
    duration: f64,
    fps: u32,
    device_audio: bool,
) -> Result<Joined, String> {
    let clips = usable(segments, fps)?;
    let first = clips.first().ok_or("The device recorded no video")?;
    // A device whose last segment holds nothing was not back.
    let connected =
        connected && segments.last().map(|s| &s.input) == clips.last().map(|c| &c.segment.input);
    let start = segments[0].delay.min(first.segment.delay);
    let gaps = gaps(&clips, start, connected, duration);
    // Every frame goes onto the first segment's first frame size.
    let canvas = first.segment.canvas.unwrap_or(first.sizes[0]);
    let canvas = (canvas.0 / 2 * 2, canvas.1 / 2 * 2);
    let mut parts = Vec::new();
    let result = (|| {
        for (index, clip) in clips.iter().enumerate() {
            let part = folder.join(format!("native-video.part{index}.mkv"));
            parts.push(part.clone());
            let next = next_start(&clips, index, connected, duration);
            let lead = if index == 0 {
                clip.segment.delay - start
            } else {
                0.0
            };
            write_part(clip, &part, canvas, fps, (lead, next), folder, index)?;
        }
        let list = folder.join("native-video.parts.txt");
        parts.push(list.clone());
        let mut text = String::new();
        for part in &parts[..clips.len()] {
            let name = part
                .file_name()
                .and_then(|n| n.to_str())
                .ok_or("Invalid part name")?;
            text.push_str(&format!("file '{name}'\n"));
        }
        fs::write(&list, text).map_err(|e| e.to_string())?;
        let video = folder.join("native-video.joined-video.mkv");
        parts.push(video.clone());
        let mut concat = deps::command("ffmpeg")?;
        concat
            .args([
                "-y",
                "-hide_banner",
                "-loglevel",
                "error",
                "-f",
                "concat",
                "-safe",
                "0",
                "-i",
            ])
            .arg(&list)
            .args(["-c", "copy"])
            .arg(&video);
        capture::ffmpeg(concat)?;
        let joined = folder.join(JOINED);
        if device_audio {
            let audio = folder.join("native-video.joined-audio.wav");
            parts.push(audio.clone());
            join_audio(folder, &clips, &audio, start, duration, MIX_BATCH)?;
            let mut mux = deps::command("ffmpeg")?;
            mux.args(["-y", "-hide_banner", "-loglevel", "error", "-i"])
                .arg(&video)
                .arg("-i")
                .arg(&audio)
                .args([
                    "-map",
                    "0:v:0",
                    "-map",
                    "1:a:0",
                    "-c:v",
                    "copy",
                    "-c:a",
                    "pcm_f32le",
                ])
                .arg(&joined);
            capture::ffmpeg(mux)?;
        } else {
            fs::rename(&video, &joined).map_err(|e| e.to_string())?;
        }
        Ok(Joined {
            input: joined,
            delay: start,
            segments: clips.iter().map(|clip| clip.segment.clone()).collect(),
            gaps: gaps.clone(),
        })
    })();
    for part in parts {
        let _ = fs::remove_file(part);
    }
    result
}

/// `clip` as a part of the joined recording: on the canvas, after `lead`
/// seconds of black and up to `next`.
fn write_part(
    clip: &Clip,
    part: &Path,
    canvas: (u32, u32),
    fps: u32,
    (lead, next): (f64, Option<f64>),
    folder: &Path,
    index: usize,
) -> Result<(), String> {
    // FFmpeg rebuilds its filters at a frame size change, which would restart
    // `STARTPTS` and the padding, so a segment that turned is first
    // letterboxed with stateless filters.
    let letterboxed = folder.join(format!("native-video.part{index}.letterboxed.mkv"));
    let input = if clip.sizes != [canvas] {
        capture::letterbox_device(&clip.segment.input, &letterboxed, canvas)?;
        letterboxed.as_path()
    } else {
        clip.segment.input.as_path()
    };
    let mut command = deps::command("ffmpeg")?;
    command
        .args(["-y", "-hide_banner", "-loglevel", "error", "-i"])
        .arg(input)
        .args([
            "-map",
            "0:v:0",
            "-an",
            "-vf",
            &clip_filter(clip, lead, next, fps),
        ]);
    if let Some(next) = next {
        let length = lead + (next - clip.segment.delay).max(1.0 / fps as f64);
        command.args(["-t", &format!("{length:.6}")]);
    }
    command
        .args([
            "-c:v", "libx264", "-preset", "veryfast", "-crf", "15", "-pix_fmt", "yuv420p", "-r",
        ])
        .arg(fps.to_string())
        .arg(part);
    let result = capture::ffmpeg(command);
    let _ = fs::remove_file(&letterboxed);
    result
}

/// Every segment's device audio, each at its place on the joined clock, which
/// starts at `origin`, in one track that ends where the take does. FFmpeg gets
/// at most `batch` tracks at once, since Windows limits a command's length.
fn join_audio(
    folder: &Path,
    clips: &[Clip],
    output: &Path,
    origin: f64,
    duration: f64,
    batch: usize,
) -> Result<(), String> {
    let mut tracks = Vec::new();
    for clip in clips {
        // A segment too short to hold audio adds none.
        let Some((video_pts, audio_pts)) = capture::device_stream_starts(&clip.segment.input)?
        else {
            continue;
        };
        let (_, filter) =
            capture::device_audio_filter(clip.segment.delay - origin, video_pts, audio_pts);
        // Only the whole mix is padded, so a long take with many drops needs
        // no track of its length for each.
        let filter = filter.trim_end_matches(",apad").to_owned();
        tracks.push((clip.segment.input.clone(), filter));
    }
    if tracks.is_empty() {
        return Err("The device recorded no audio".into());
    }
    let mut mixes = Vec::new();
    let result = (|| {
        if tracks.len() > batch {
            for (index, tracks) in tracks.chunks(batch).enumerate() {
                let part = folder.join(format!("native-video.joined-audio{index}.wav"));
                mixes.push((part.clone(), "anull".to_owned()));
                mix(tracks, &part, None)?;
            }
            tracks = mixes.clone();
        }
        mix(&tracks, output, Some((duration - origin).max(0.001)))
    })();
    for (part, _) in mixes {
        let _ = fs::remove_file(part);
    }
    result
}

/// Mixes the audio of `tracks`, each through its filter, into `output`,
/// padded or cut to `length` seconds when it is given.
fn mix(tracks: &[(PathBuf, String)], output: &Path, length: Option<f64>) -> Result<(), String> {
    let mut mix = deps::command("ffmpeg")?;
    mix.args(["-y", "-hide_banner", "-loglevel", "error"]);
    let mut graph = String::new();
    let mut labels = String::new();
    for (index, (input, filter)) in tracks.iter().enumerate() {
        mix.arg("-i").arg(input);
        graph.push_str(&format!("[{index}:a:0]{filter}[a{index}];"));
        labels.push_str(&format!("[a{index}]"));
    }
    graph.push_str(&format!(
        "{labels}amix=inputs={}:duration=longest:normalize=0{}[mix]",
        tracks.len(),
        if length.is_some() { ",apad" } else { "" }
    ));
    mix.args(["-filter_complex", &graph, "-map", "[mix]"]);
    if let Some(length) = length {
        mix.args(["-t", &format!("{length:.6}")]);
    }
    mix.args(["-ar", "48000", "-ac", "1", "-c:a", "pcm_f32le"])
        .arg(output);
    capture::ffmpeg(mix)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::Write,
        process::{Command, Stdio},
        sync::atomic::AtomicUsize,
    };

    /// A process that runs until it is killed, or one that fails at once.
    fn process(lasting: bool) -> Child {
        let mut command = if cfg!(windows) {
            let mut command = Command::new("cmd");
            command.args([
                "/C",
                if lasting {
                    "ping -n 60 127.0.0.1"
                } else {
                    "exit 2"
                },
            ]);
            command
        } else {
            let mut command = Command::new("sh");
            command.args(["-c", if lasting { "sleep 60" } else { "exit 2" }]);
            command
        };
        command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap()
    }
    fn running(lasting: bool) -> Running {
        Running {
            child: process(lasting),
            window_title: None,
            log: None,
        }
    }
    fn segment(index: usize, delay: f64) -> Segment {
        Segment {
            input: PathBuf::from(format!("native-video.{index}.mkv")),
            delay,
            canvas: Some((64, 128)),
            lost: None,
        }
    }
    fn inputs(segments: &[Segment]) -> Vec<&Path> {
        segments.iter().map(|s| s.input.as_path()).collect()
    }

    /// A device that is back once ADB has been asked `away` times.
    #[derive(Clone, Default)]
    struct Device {
        away: usize,
        /// Its scrcpy ends as soon as it has started.
        failing: bool,
        /// Its scrcpy gives no first frame for this long, then fails to start.
        asleep: Option<Duration>,
        /// ADB does not answer until it is told to stop.
        silent: bool,
        /// What each scrcpy it starts logs.
        log: Option<PathBuf>,
        asked: Arc<AtomicUsize>,
        launched: Arc<Mutex<Vec<usize>>>,
        stopped: Arc<AtomicUsize>,
    }
    impl Launcher for Device {
        fn ready(&mut self, cancel: &AtomicBool) -> bool {
            let asked = self.asked.fetch_add(1, Ordering::SeqCst);
            while self.silent && !cancel.load(Ordering::SeqCst) {
                thread::sleep(Duration::from_millis(5));
            }
            !self.silent && asked >= self.away
        }
        fn launch(
            &mut self,
            index: usize,
            cancel: &AtomicBool,
        ) -> Result<(Segment, Running), String> {
            self.launched.lock().unwrap().push(index);
            if let Some(asleep) = self.asleep {
                let began = Instant::now();
                while began.elapsed() < asleep && !cancel.load(Ordering::SeqCst) {
                    thread::sleep(Duration::from_millis(5));
                }
                return Err("Capture produced no frames".into());
            }
            let running = Running {
                log: self.log.clone(),
                ..running(!self.failing)
            };
            Ok((segment(index, index as f64 * 10.0), running))
        }
        fn stop(&mut self, mut running: Running) -> Result<(), String> {
            self.stopped.fetch_add(1, Ordering::SeqCst);
            if let Ok(Some(status)) = running.child.try_wait() {
                return Err(format!("Video capture exited: {status}"));
            }
            running.child.kill().map_err(|e| e.to_string())?;
            running.child.wait().map_err(|e| e.to_string())?;
            Ok(())
        }
    }
    fn start(device: &Device, running: Running) -> DeviceLink {
        watching(device, running, STALL)
    }
    fn watching(device: &Device, running: Running, stall: Duration) -> DeviceLink {
        DeviceLink::watching(
            Box::new(device.clone()),
            Instant::now(),
            segment(0, 0.5),
            running,
            stall,
        )
    }

    /// Polls `link` until `connected` is `want`, up to `seconds`.
    fn wait_for(link: &DeviceLink, want: bool, seconds: u64) -> bool {
        let deadline = Instant::now() + Duration::from_secs(seconds);
        while Instant::now() < deadline {
            if link.connected() == want {
                return true;
            }
            thread::sleep(Duration::from_millis(10));
        }
        false
    }

    #[test]
    fn device_recorder_records_again_after_the_device_returns() {
        let device = Device {
            away: 2,
            ..Device::default()
        };
        // The first scrcpy ends at once, as it does when the device drops.
        let started = Instant::now();
        let link = start(&device, running(false));
        assert!(wait_for(&link, false, 5), "the drop was not noticed");
        // Without frame reports, the video counts as lost when scrcpy ended.
        let lost = link.lost_since().expect("no time of the loss");
        assert!(lost >= started && lost <= Instant::now());
        assert!(
            wait_for(&link, true, 10),
            "the device was not recorded again"
        );
        // ADB was asked until the device was back.
        assert!(device.asked.load(Ordering::SeqCst) >= 3);
        assert_eq!(*device.launched.lock().unwrap(), [1]);
        let recorded = link.stop();
        assert!(recorded.connected);
        assert!(recorded.failure.is_none(), "{:?}", recorded.failure);
        assert_eq!(
            inputs(&recorded.segments),
            inputs(&[segment(0, 0.5), segment(1, 10.0)])
        );
        // Only the first one lost its device.
        assert!(recorded.segments[0].lost.is_some());
        assert_eq!(recorded.segments[1].lost, None);
    }

    #[test]
    fn a_device_that_does_not_return_leaves_its_first_segment() {
        let device = Device {
            away: usize::MAX,
            ..Device::default()
        };
        let link = start(&device, running(false));
        assert!(wait_for(&link, false, 5));
        let began = Instant::now();
        let recorded = link.stop();
        assert!(began.elapsed() < Duration::from_secs(2), "stop waited");
        assert!(!recorded.connected);
        assert_eq!(inputs(&recorded.segments), inputs(&[segment(0, 0.5)]));
    }

    #[test]
    fn a_running_device_is_stopped_with_the_take() {
        let device = Device::default();
        let link = start(&device, running(true));
        thread::sleep(Duration::from_millis(500));
        assert!(link.connected());
        assert_eq!(link.lost_since(), None);
        let recorded = link.stop();
        assert!(recorded.connected && recorded.failure.is_none());
        assert_eq!(recorded.segments, [segment(0, 0.5)]);
        assert!(device.launched.lock().unwrap().is_empty());
    }

    /// A scrcpy still running that has logged what it logs at a drop.
    fn disconnecting(folder: &Path) -> Running {
        let log = folder.join("capture.log");
        fs::write(
            &log,
            "INFO: Texture: 64x128\r\nWARN: Device disconnected\r\n",
        )
        .unwrap();
        Running {
            log: Some(log),
            ..running(true)
        }
    }

    #[test]
    fn a_drop_is_noticed_before_scrcpy_ends() {
        let folder = tempfile::tempdir().unwrap();
        let device = Device {
            away: usize::MAX,
            ..Device::default()
        };
        let link = start(&device, disconnecting(folder.path()));
        assert!(wait_for(&link, false, 5), "the drop was not noticed");
        let recorded = link.stop();
        assert!(!recorded.connected && recorded.failure.is_none());
        assert!(recorded.segments[0].lost.is_some());
        // It was closed, so its file is complete.
        assert_eq!(device.stopped.load(Ordering::SeqCst), 1);
        // A stop is no drop.
        let log = folder.path().join("stopped.log");
        fs::write(&log, "WARN: Killing the server...\n").unwrap();
        for path in [Some(log), None] {
            let mut log = Log::new(path, Instant::now());
            log.update(Instant::now());
            assert!(!log.disconnected);
        }
    }

    #[test]
    fn a_drop_just_before_stop_fails_no_take() {
        // Stop comes before the link has looked at scrcpy again.
        let folder = tempfile::tempdir().unwrap();
        let mut ended = running(false);
        while matches!(ended.child.try_wait(), Ok(None)) {
            thread::sleep(Duration::from_millis(5));
        }
        for dropped in [ended, disconnecting(folder.path())] {
            let device = Device {
                away: usize::MAX,
                ..Device::default()
            };
            let recorded = start(&device, dropped).stop();
            assert!(!recorded.connected);
            assert!(recorded.failure.is_none(), "{:?}", recorded.failure);
            assert!(recorded.segments[0].lost.is_some());
        }
    }

    #[test]
    fn stop_does_not_wait_for_adb() {
        let device = Device {
            silent: true,
            ..Device::default()
        };
        let link = start(&device, running(false));
        let deadline = Instant::now() + Duration::from_secs(5);
        while device.asked.load(Ordering::SeqCst) == 0 && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(5));
        }
        let began = Instant::now();
        assert!(!link.stop().connected);
        assert!(began.elapsed() < Duration::from_secs(2), "stop waited");
        assert_eq!(device.asked.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn a_scrcpy_that_keeps_failing_is_started_less_and_less() {
        let waits: Vec<u64> = [0, 1, 2, 3, 4, 5, 6, 100]
            .map(|failed| retry_wait(failed).as_secs())
            .into();
        assert_eq!(waits, [0, 0, 1, 2, 4, 8, 10, 10]);
        let device = Device {
            failing: true,
            ..Device::default()
        };
        let link = start(&device, running(false));
        // At once, then 1 s and 2 s after it failed again.
        thread::sleep(Duration::from_millis(2500));
        let recorded = link.stop();
        let launched = device.launched.lock().unwrap().len();
        assert!((1..=3).contains(&launched), "{launched} starts");
        // The last one may have come together with Stop.
        assert!((launched..=launched + 1).contains(&recorded.segments.len()));
    }

    #[test]
    fn a_headset_that_gives_no_frame_is_tried_less_and_less() {
        let device = Device {
            asleep: Some(Duration::from_millis(10)),
            ..Device::default()
        };
        let link = start(&device, running(false));
        // At once, then 1 s and 2 s after a failed start; every second it
        // would be four or five.
        thread::sleep(Duration::from_millis(4500));
        let recorded = link.stop();
        let launched = device.launched.lock().unwrap().len();
        assert!((1..=3).contains(&launched), "{launched} starts");
        assert_eq!(inputs(&recorded.segments), inputs(&[segment(0, 0.5)]));
    }

    #[test]
    fn stop_does_not_wait_for_a_headset_that_gives_no_frame() {
        let device = Device {
            asleep: Some(Duration::from_secs(30)),
            ..Device::default()
        };
        let link = start(&device, running(false));
        let deadline = Instant::now() + Duration::from_secs(5);
        while device.launched.lock().unwrap().is_empty() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(5));
        }
        let began = Instant::now();
        let recorded = link.stop();
        assert!(began.elapsed() < Duration::from_secs(2), "stop waited");
        assert_eq!(*device.launched.lock().unwrap(), [1]);
        assert!(!recorded.connected && recorded.failure.is_none());
        assert_eq!(inputs(&recorded.segments), inputs(&[segment(0, 0.5)]));
    }

    #[test]
    fn a_failed_start_leaves_no_file() {
        let folder = tempfile::tempdir().unwrap();
        for (index, started, kept) in [
            (0, Err("no frames".to_string()), true),
            (1, Ok(()), true),
            (2, Err("no frames".to_string()), false),
        ] {
            let (input, _) = ScrcpyLauncher::files(folder.path(), index);
            fs::write(&input, b"stub").unwrap();
            assert_eq!(discard_failed(index, &input, started.clone()), started);
            assert_eq!(input.exists(), kept, "segment {index}");
        }
    }

    /// What scrcpy logs before a Quest's first frame, and a phone's.
    const QUEST: &str = "[server] INFO: Device: [Oculus] oculus Quest 3 (Android 14)\n";
    const PHONE: &str = "[server] INFO: Device: [Google] google Pixel 8 (Android 17)\n";

    #[test]
    fn a_quest_without_new_frames_is_recorded_again() {
        let folder = tempfile::tempdir().unwrap();
        let log = folder.path().join("capture.log");
        fs::write(
            &log,
            format!("{QUEST}INFO: Texture: 64x128\nINFO: 30 fps\n"),
        )
        .unwrap();
        // ADB does not see it at first, so the loss shows long enough.
        let device = Device {
            away: 1,
            ..Device::default()
        };
        let first = Running {
            log: Some(log.clone()),
            ..running(true)
        };
        // Long beside the pauses below, so a busy machine stalls nothing.
        let stall = Duration::from_secs(3);
        let link = watching(&device, first, stall);
        // While scrcpy reports frames, it is not stalled, even when one
        // second has none.
        let reporting = Instant::now();
        for line in [
            "INFO: 0 fps (+3 frames skipped)\n",
            "INFO: 0 fps\n",
            "INFO: 30 fps\n",
        ] {
            thread::sleep(Duration::from_millis(300));
            fs::OpenOptions::new()
                .append(true)
                .open(&log)
                .unwrap()
                .write_all(line.as_bytes())
                .unwrap();
        }
        assert!(link.connected(), "a capture with frames counted as stalled");
        assert!(device.launched.lock().unwrap().is_empty());
        // Then only empty seconds: lost from its last frame, ended, and
        // recorded again.
        let last = Instant::now();
        fs::OpenOptions::new()
            .append(true)
            .open(&log)
            .unwrap()
            .write_all(b"INFO: 0 fps\nINFO: 0 fps\n")
            .unwrap();
        assert!(wait_for(&link, false, 10), "the stall was not noticed");
        let lost = link.lost_since().expect("no time of the loss");
        // Not from when it was noticed, a stall later.
        assert!(
            lost >= reporting && lost <= last + stall / 2,
            "{:?}",
            lost.saturating_duration_since(last)
        );
        assert!(wait_for(&link, true, 5), "not recorded again");
        assert_eq!(
            device.stopped.load(Ordering::SeqCst),
            1,
            "the stalled scrcpy runs on"
        );
        assert_eq!(*device.launched.lock().unwrap(), [1]);
        // A Quest was lost with its last frame, so none is held after it.
        let recorded = link.stop();
        assert_eq!(recorded.segments, [segment(0, 0.5), segment(1, 10.0)]);
    }

    #[test]
    fn a_phone_on_a_still_screen_is_not_stalled() {
        // A phone sends no frames while nothing on its screen changes.
        let folder = tempfile::tempdir().unwrap();
        let log = folder.path().join("capture.log");
        fs::write(
            &log,
            format!("{PHONE}INFO: 30 fps\nINFO: 0 fps\nINFO: 0 fps\n"),
        )
        .unwrap();
        let first = Running {
            log: Some(log.clone()),
            ..running(true)
        };
        let stall = Duration::from_millis(300);
        let link = watching(&Device::default(), first, stall);
        thread::sleep(Duration::from_millis(1000));
        assert!(link.connected(), "a still screen counted as stalled");
        assert_eq!(link.stop().segments.len(), 1);
        // And when it drops, its video is lost from then, not from the last
        // change on its screen.
        let start = Instant::now();
        let mut frames = Log::new(Some(log), start);
        let dropped = start + Duration::from_secs(60);
        frames.update(dropped);
        assert_eq!(frames.lost(dropped), dropped);
    }

    #[test]
    fn a_capture_that_reports_no_frames_is_not_judged() {
        // Without `--print-fps` lines, as outside Windows, only scrcpy's end
        // counts.
        let folder = tempfile::tempdir().unwrap();
        let log = folder.path().join("capture.log");
        fs::write(&log, format!("{QUEST}INFO: Texture: 64x128\n")).unwrap();
        let first = Running {
            log: Some(log),
            ..running(true)
        };
        let stall = Duration::from_millis(300);
        let link = watching(&Device::default(), first, stall);
        thread::sleep(Duration::from_millis(1000));
        assert!(link.connected());
        assert!(link.stop().connected);
    }

    #[test]
    fn frames_are_counted_from_the_fps_lines() {
        assert_eq!(fps_frames("INFO: 30 fps"), Some(30));
        assert_eq!(fps_frames("INFO: 0 fps"), Some(0));
        assert_eq!(fps_frames("INFO: 0 fps (+3 frames skipped)\r"), Some(3));
        assert_eq!(fps_frames("INFO: 58 fps (+2 frames skipped)"), Some(60));
        assert_eq!(fps_frames("INFO: Texture: 1832x1920"), None);
        assert_eq!(fps_frames("INFO: Renderer: direct3d"), None);
        assert_eq!(fps_frames("WARN: 30 fps"), None);
        // Only whole lines are read; the rest waits for its newline.
        let folder = tempfile::tempdir().unwrap();
        let log = folder.path().join("capture.log");
        fs::write(&log, format!("{QUEST}INFO: 0 fps\nINFO: 3")).unwrap();
        let start = Instant::now();
        let mut frames = Log::new(Some(log.clone()), start);
        frames.update(start + Duration::from_secs(1));
        assert!(frames.reporting);
        assert_eq!(frames.last, start);
        fs::OpenOptions::new()
            .append(true)
            .open(&log)
            .unwrap()
            .write_all(b"0 fps\n")
            .unwrap();
        frames.update(start + Duration::from_secs(2));
        assert_eq!(frames.last, start + Duration::from_secs(2));
        assert!(!frames.stalled(start + Duration::from_secs(6), Duration::from_secs(5)));
        assert!(frames.stalled(start + Duration::from_secs(7), Duration::from_secs(5)));
    }

    #[test]
    fn a_quest_that_keeps_stalling_is_started_less_and_less() {
        // Each start delivers one frame and then none, as with a headset
        // asleep: it ran for the whole stall, but recorded nothing.
        let folder = tempfile::tempdir().unwrap();
        let log = folder.path().join("capture.log");
        fs::write(&log, format!("{QUEST}INFO: 1 fps\nINFO: 0 fps\n")).unwrap();
        let device = Device {
            log: Some(log.clone()),
            ..Device::default()
        };
        let first = Running {
            log: Some(log),
            ..running(true)
        };
        let link = watching(&device, first, Duration::from_millis(200));
        thread::sleep(Duration::from_millis(3000));
        link.stop();
        // At once, then 1 s and 2 s after it stalled again.
        let launched = device.launched.lock().unwrap().len();
        assert!((1..=3).contains(&launched), "{launched} starts");
        assert!(device.stopped.load(Ordering::SeqCst) >= launched);
    }

    #[test]
    fn asks_adb_long_enough_for_its_server_to_start() {
        let answer = |state: &'static str| {
            move |args: &[&str], timeout: Duration| {
                assert_eq!(args, ["get-state"]);
                // The server's first USB scan alone takes 5.3 s on a PC here.
                assert!(timeout >= Duration::from_secs(20), "{timeout:?}");
                Some(state.to_owned())
            }
        };
        assert!(device_ready(answer("device\r\n")));
        assert!(!device_ready(answer("offline\n")));
        assert!(!device_ready(|_, _| None));
    }

    /// A clip whose video ends at `video_end` and whose device was lost at
    /// `lost`.
    fn clip(index: usize, delay: f64, video_end: f64, lost: Option<f64>) -> Clip {
        Clip {
            segment: Segment {
                lost,
                ..segment(index, delay)
            },
            video_end,
            sizes: vec![(64, 128)],
        }
    }

    #[test]
    fn gaps_run_from_each_end_to_the_next_first_frame() {
        let clips = [clip(0, 0.5, 1.5, Some(1.4)), clip(1, 3.0, 4.0, None)];
        let gap = |start, end| Gap { start, end };
        assert_eq!(gaps(&clips, 0.5, true, 5.0), [gap(1.5, 3.0)]);
        // The first segment, from 0.2 s, was left out.
        assert_eq!(gaps(&clips, 0.2, true, 5.0), [gap(0.2, 0.5), gap(1.5, 3.0)]);
        // Not back at Stop: the tail is a gap too.
        assert_eq!(
            gaps(&clips, 0.5, false, 5.0),
            [gap(1.5, 3.0), gap(4.0, 5.0)]
        );
        assert_eq!(next_start(&clips, 0, true, 5.0), Some(3.0));
        assert_eq!(next_start(&clips, 1, true, 5.0), None);
        assert_eq!(next_start(&clips, 1, false, 5.0), Some(5.0));
        // A still screen sends no frames: the device was there until its loss.
        let still = [clip(0, 0.5, 1.5, Some(2.25)), clip(1, 3.0, 4.0, None)];
        assert_eq!(gaps(&still, 0.5, true, 5.0), [gap(2.25, 3.0)]);
        assert_eq!(
            clip_filter(&still[0], 0.0, Some(3.0), 30),
            "setpts=PTS-STARTPTS,fps=30,tpad=stop_mode=clone:stop_duration=0.750000,\
             tpad=stop_mode=add:stop_duration=2.500000:color=black"
        );
        assert_eq!(
            clip_filter(&clips[0], 0.25, Some(3.0), 30),
            "setpts=PTS-STARTPTS,fps=30,tpad=start_mode=add:start_duration=0.250000:color=black,\
             tpad=stop_mode=add:stop_duration=2.500000:color=black"
        );
        assert_eq!(
            clip_filter(&clips[1], 0.0, None, 30),
            "setpts=PTS-STARTPTS,fps=30"
        );
        // Lost only once the next one had begun: no gap.
        assert!(gaps(
            &[clip(0, 0.5, 1.5, Some(3.5)), clips[1].clone()],
            0.5,
            true,
            5.0
        )
        .is_empty());
    }

    /// A one-second device recording: `color` frames at 30 fps, and a tone.
    fn recording(folder: &Path, name: &str, color: &str) -> PathBuf {
        recording_of(folder, name, color, 1.0, 1.0)
    }
    /// One with `video` seconds of frames and `audio` seconds of the tone.
    fn recording_of(folder: &Path, name: &str, color: &str, video: f64, audio: f64) -> PathBuf {
        let path = folder.join(name);
        let mut command = deps::command("ffmpeg").unwrap();
        command
            .args(["-y", "-v", "error", "-f", "lavfi", "-i"])
            .arg(format!("color=c={color}:s=64x128:r=30:d={video}"))
            .args(["-f", "lavfi", "-i"])
            .arg(format!("sine=f=440:r=48000:d={audio}"))
            .args([
                "-c:v",
                "libx264",
                "-preset",
                "ultrafast",
                "-pix_fmt",
                "yuv420p",
                "-c:a",
                "aac",
            ])
            .arg(&path);
        capture::ffmpeg(command).unwrap();
        path
    }
    /// The average colour of `video`'s frame at `seconds`.
    fn rgb(video: &Path, seconds: f64) -> [u8; 3] {
        let mut command = deps::command("ffmpeg").unwrap();
        command
            .args(["-v", "error", "-ss", &format!("{seconds:.3}"), "-i"])
            .arg(video)
            .args([
                "-frames:v",
                "1",
                "-vf",
                "scale=1:1",
                "-f",
                "rawvideo",
                "-pix_fmt",
                "rgb24",
                "-",
            ]);
        let output = capture::output_with_timeout(command, Duration::from_secs(30)).unwrap();
        assert!(output.status.success());
        [output.stdout[0], output.stdout[1], output.stdout[2]]
    }
    /// The loudest sample of `track` between `from` and `to` seconds.
    fn peak(track: &Path, from: f64, to: f64) -> f32 {
        let mut reader = hound::WavReader::open(track).unwrap();
        let rate = reader.spec().sample_rate as f64;
        reader
            .samples::<f32>()
            .map(Result::unwrap)
            .enumerate()
            .filter(|(at, _)| (from * rate..to * rate).contains(&(*at as f64)))
            .fold(0.0, |peak, (_, sample)| peak.max(sample.abs()))
    }

    #[test]
    #[ignore = "Requires FFmpeg; joins synthetic device recordings around a drop"]
    fn actual_device_segments_black_out_the_gaps() {
        let red = |[r, g, b]: [u8; 3]| r > 180 && g < 80 && b < 80;
        let green = |[r, g, b]: [u8; 3]| g > 90 && r < 80 && b < 80;
        let black = |[r, g, b]: [u8; 3]| r < 30 && g < 30 && b < 30;
        let folder = tempfile::tempdir().unwrap();
        let folder = folder.path();
        // Red from 0.5 s to 1.5 s, the device gone, green from 3 s to 4 s.
        let segments = [
            Segment {
                input: recording(folder, "native-video.mkv", "red"),
                delay: 0.5,
                canvas: Some((64, 128)),
                lost: Some(1.5),
            },
            Segment {
                input: recording(folder, "native-video.1.mkv", "green"),
                delay: 3.0,
                canvas: Some((64, 128)),
                lost: None,
            },
        ];
        let joined = join(folder, &segments, true, 5.0, 30, true).unwrap();
        assert_eq!(joined.gaps.len(), 1, "{:?}", joined.gaps);
        let gap = joined.gaps[0];
        assert!(
            (gap.start - 1.5).abs() < 0.1 && (gap.end - 3.0).abs() < 1e-9,
            "{gap:?}"
        );
        capture::finalize(
            folder,
            &joined.input,
            Duration::from_secs(5),
            0.5,
            30,
            true,
            true,
            serde_json::Map::new(),
        )
        .unwrap();
        let video = folder.join("video.mp4");
        assert!(red(rgb(&video, 1.0)), "{:?}", rgb(&video, 1.0));
        assert!(black(rgb(&video, 2.2)), "{:?}", rgb(&video, 2.2));
        assert!(green(rgb(&video, 3.5)), "{:?}", rgb(&video, 3.5));
        // After its last frame the take ends on it, as every take does.
        assert!(green(rgb(&video, 4.7)), "{:?}", rgb(&video, 4.7));
        // The device's tone plays with each of its stretches, not in the gap.
        let system = folder.join("system.wav");
        assert!(peak(&system, 0.7, 1.3) > 0.1);
        assert!(peak(&system, 1.8, 2.8) < 0.01);
        assert!(peak(&system, 3.2, 3.8) > 0.1);
        let leftovers: Vec<_> = fs::read_dir(folder)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|name| name.contains(".part"))
            .collect();
        assert!(leftovers.is_empty(), "{leftovers:?}");

        // Not back before Stop: black from the drop to the end.
        let tail = tempfile::tempdir().unwrap();
        let tail = tail.path();
        let only = [Segment {
            input: recording(tail, "native-video.mkv", "red"),
            delay: 0.5,
            canvas: Some((64, 128)),
            lost: Some(1.5),
        }];
        let joined = join(tail, &only, false, 3.0, 30, false).unwrap();
        assert_eq!(joined.gaps.len(), 1);
        assert!((joined.gaps[0].end - 3.0).abs() < 1e-9);
        capture::finalize(
            tail,
            &joined.input,
            Duration::from_secs(3),
            0.5,
            30,
            false,
            true,
            serde_json::Map::new(),
        )
        .unwrap();
        let video = tail.join("video.mp4");
        assert!(red(rgb(&video, 1.0)));
        assert!(black(rgb(&video, 2.5)), "{:?}", rgb(&video, 2.5));
    }

    #[test]
    #[ignore = "Requires FFmpeg; joins synthetic device recordings that hold little or no video"]
    fn actual_device_segments_hold_a_still_screen_and_leave_out_empty_ones() {
        let red = |[r, g, b]: [u8; 3]| r > 180 && g < 80 && b < 80;
        let green = |[r, g, b]: [u8; 3]| g > 90 && r < 80 && b < 80;
        let black = |[r, g, b]: [u8; 3]| r < 30 && g < 30 && b < 30;
        let folder = tempfile::tempdir().unwrap();
        let folder = folder.path();
        let segment = |input: PathBuf, delay: f64, lost: Option<f64>| Segment {
            input,
            delay,
            canvas: Some((64, 128)),
            lost,
        };
        let empty = folder.join("native-video.1.mkv");
        fs::write(&empty, b"").unwrap();
        let segments = [
            // A phone whose screen stood still from 1.5 s, lost at 2 s.
            segment(recording(folder, "native-video.mkv", "red"), 0.5, Some(2.0)),
            // Lost before its first frame was written.
            segment(empty, 2.4, Some(2.5)),
            // Lost after three frames.
            segment(
                recording_of(folder, "native-video.2.mkv", "green", 0.1, 0.1),
                3.0,
                Some(3.1),
            ),
            // A headset whose frames stopped at 5 s and whose sound ran on.
            segment(
                recording_of(folder, "native-video.3.mkv", "green", 1.0, 2.0),
                4.0,
                Some(5.0),
            ),
            segment(recording(folder, "native-video.4.mkv", "red"), 7.0, None),
        ];
        let joined = join(folder, &segments, true, 8.0, 30, true).unwrap();
        assert_eq!(joined.segments.len(), 4);
        assert!(joined.segments.iter().all(|s| s.input != segments[1].input));
        let expected = [(2.0, 3.0), (3.1, 4.0), (5.0, 7.0)];
        assert_eq!(joined.gaps.len(), expected.len(), "{:?}", joined.gaps);
        for (gap, (start, end)) in joined.gaps.iter().zip(expected) {
            assert!(
                (gap.start - start).abs() < 0.1 && (gap.end - end).abs() < 1e-9,
                "{:?}",
                joined.gaps
            );
        }
        capture::finalize(
            folder,
            &joined.input,
            Duration::from_secs(8),
            0.5,
            30,
            true,
            true,
            serde_json::Map::new(),
        )
        .unwrap();
        let video = folder.join("video.mp4");
        for at in [1.0, 1.8, 7.5] {
            assert!(red(rgb(&video, at)), "{at}: {:?}", rgb(&video, at));
        }
        for at in [2.5, 3.5, 5.5, 6.8] {
            assert!(black(rgb(&video, at)), "{at}: {:?}", rgb(&video, at));
        }
        assert!(green(rgb(&video, 4.5)), "{:?}", rgb(&video, 4.5));
        let system = folder.join("system.wav");
        assert!(peak(&system, 5.2, 5.8) > 0.1);
        assert!(peak(&system, 6.2, 6.8) < 0.01);
        assert!(peak(&system, 7.2, 7.8) > 0.1);
        // Mixed in batches, as with very many segments, it is the same.
        let clips = usable(&segments, 30).unwrap();
        let batched = folder.join("batched.wav");
        join_audio(folder, &clips, &batched, 0.5, 8.0, 3).unwrap();
        for (from, to, tone) in [
            (0.2, 0.8, true),
            (1.2, 2.3, false),
            (3.7, 5.3, true),
            (5.7, 6.3, false),
            (6.7, 7.3, true),
        ] {
            assert_eq!(peak(&batched, from, to) > 0.1, tone, "{from}");
        }
        assert!(!folder.join("native-video.joined-audio0.wav").exists());
    }

    #[test]
    #[ignore = "Requires FFmpeg; joins synthetic device recordings whose first is empty"]
    fn actual_device_segments_start_black_when_the_first_is_empty() {
        let folder = tempfile::tempdir().unwrap();
        let folder = folder.path();
        let empty = folder.join("native-video.mkv");
        fs::write(&empty, b"").unwrap();
        let segment = |input: PathBuf, delay: f64, lost: Option<f64>| Segment {
            input,
            delay,
            canvas: Some((64, 128)),
            lost,
        };
        let segments = [
            segment(empty, 0.5, Some(0.6)),
            segment(recording(folder, "native-video.1.mkv", "red"), 2.5, None),
        ];
        let joined = join(folder, &segments, true, 3.5, 30, true).unwrap();
        assert_eq!(
            joined.gaps,
            [Gap {
                start: 0.5,
                end: 2.5
            }]
        );
        assert_eq!(joined.delay, 0.5);
        capture::finalize(
            folder,
            &joined.input,
            Duration::from_millis(3500),
            joined.delay,
            30,
            true,
            true,
            serde_json::Map::new(),
        )
        .unwrap();
        let video = folder.join("video.mp4");
        for at in [0.2, 1.0, 2.3] {
            assert!(rgb(&video, at).iter().all(|c| *c < 30), "{at}");
        }
        let [r, g, b] = rgb(&video, 3.0);
        assert!(r > 180 && g < 80 && b < 80, "{:?}", [r, g, b]);
        let system = folder.join("system.wav");
        assert!(peak(&system, 0.0, 2.3) < 0.01);
        assert!(peak(&system, 2.7, 3.3) > 0.1);
    }
}
