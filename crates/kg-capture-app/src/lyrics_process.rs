use std::collections::VecDeque;
use std::env;
use std::future::Future;
use std::mem::size_of;
use std::os::windows::io::AsRawHandle;
use std::pin::Pin;
use std::process::{Child, Command};
use std::sync::{Arc, Mutex, mpsc};
use std::task::{Context, Poll, Waker};
use std::thread;
use std::time::Duration;

use ipc_channel::ipc::{self, IpcOneShotServer, IpcReceiver, IpcSender};
use kg_capture_protocol::{LyricTimeline, PlaybackPosition, SessionNonce};
use serde::{Deserialize, Serialize};
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
    SetInformationJobObject,
};
use windows::core::PCWSTR;

use crate::settings::AlignmentSetting;

pub const LYRICS_WINDOW_FLAG: &str = "--lyrics-window";
const IPC_FLAG: &str = "--ipc";
const NONCE_FLAG: &str = "--nonce";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LyricsWindowLaunchArgs {
    pub ipc_endpoint: String,
    pub nonce: SessionNonce,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LyricsAppearanceSnapshot {
    pub background_rgba: [f32; 4],
    pub text_rgba: [f32; 4],
    pub highlight_rgba: [f32; 4],
    pub font_family: String,
    pub alignment: SerializedAlignment,
    pub active_font_size: f32,
    pub candidate_font_size: f32,
    pub show_previous_line: bool,
    pub candidate_line_count: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum SerializedAlignment {
    Left,
    Center,
    Right,
}

impl From<AlignmentSetting> for SerializedAlignment {
    fn from(value: AlignmentSetting) -> Self {
        match value {
            AlignmentSetting::Left => Self::Left,
            AlignmentSetting::Center => Self::Center,
            AlignmentSetting::Right => Self::Right,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum LyricsWindowCommand {
    SyncAppearance(LyricsAppearanceSnapshot),
    SetTimeline(Option<LyricTimeline>),
    SetPlayback(Option<PlaybackPosition>),
    Focus,
    Shutdown,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum LyricsWindowEvent {
    Closed,
}

#[derive(Serialize, Deserialize)]
pub struct LyricsHandshake {
    pub nonce: SessionNonce,
    pub process_id: u32,
    pub command_sender: IpcSender<LyricsWindowCommand>,
    pub event_receiver: IpcReceiver<LyricsWindowEvent>,
}

pub struct LyricsWindowProcess {
    pub process_id: u32,
    command_sender: IpcSender<LyricsWindowCommand>,
    event_receiver: Option<IpcReceiver<LyricsWindowEvent>>,
    child: Child,
    _job: Option<ProcessJob>,
}

impl LyricsWindowProcess {
    pub fn spawn() -> Result<Self, String> {
        let executable =
            env::current_exe().map_err(|error| format!("locate current executable: {error}"))?;
        let (server, endpoint) = IpcOneShotServer::<LyricsHandshake>::new()
            .map_err(|error| format!("create lyrics IPC server: {error}"))?;
        let mut nonce_bytes = [0u8; 16];
        getrandom::fill(&mut nonce_bytes)
            .map_err(|error| format!("create lyrics IPC nonce: {error}"))?;
        let nonce = SessionNonce(nonce_bytes);
        let nonce_text = encode_nonce(nonce);

        // Windows requires the one-shot IPC server to accept before the child connects.
        let (accept_tx, accept_rx) = mpsc::sync_channel(1);
        thread::Builder::new()
            .name("kg-capture-lyrics-accept".into())
            .spawn(move || {
                let _ = accept_tx.send(server.accept());
            })
            .map_err(|error| format!("start lyrics IPC accept thread: {error}"))?;

        let mut child = Command::new(&executable)
            .args([
                LYRICS_WINDOW_FLAG,
                IPC_FLAG,
                &endpoint,
                NONCE_FLAG,
                &nonce_text,
            ])
            .spawn()
            .map_err(|error| format!("launch lyrics window process: {error}"))?;

        let job = match ProcessJob::bind(&child) {
            Ok(job) => Some(job),
            Err(error) => {
                tracing::warn!(%error, "failed to attach lyrics child process to Job Object");
                None
            }
        };

        let handshake = match accept_rx.recv_timeout(Duration::from_secs(10)) {
            Ok(Ok((_, handshake))) => handshake,
            Ok(Err(error)) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("accept lyrics IPC connection: {error}"));
            }
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!(
                    "lyrics window process handshake timed out: {error}"
                ));
            }
        };

        if handshake.nonce != nonce {
            let _ = child.kill();
            let _ = child.wait();
            return Err("lyrics window IPC nonce mismatch".into());
        }
        if handshake.process_id != child.id() {
            let _ = child.kill();
            let _ = child.wait();
            return Err("lyrics window IPC handshake came from unexpected process".into());
        }

        Ok(Self {
            process_id: handshake.process_id,
            command_sender: handshake.command_sender,
            event_receiver: Some(handshake.event_receiver),
            child,
            _job: job,
        })
    }

    pub fn take_event_receiver(&mut self) -> Option<IpcReceiver<LyricsWindowEvent>> {
        self.event_receiver.take()
    }

    pub fn send(&self, command: LyricsWindowCommand) -> Result<(), String> {
        self.command_sender
            .send(command)
            .map_err(|error| format!("send lyrics window command: {error}"))
    }

    pub fn shutdown(mut self) {
        let _ = self.command_sender.send(LyricsWindowCommand::Shutdown);
        let deadline = std::time::Instant::now() + Duration::from_millis(500);
        while std::time::Instant::now() < deadline {
            match self.child.try_wait() {
                Ok(Some(_)) => return,
                Ok(None) => thread::sleep(Duration::from_millis(15)),
                Err(_) => break,
            }
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

pub struct LyricsWindowClient {
    pub command_receiver: IpcReceiver<LyricsWindowCommand>,
    pub event_sender: IpcSender<LyricsWindowEvent>,
}

impl LyricsWindowClient {
    pub fn connect(args: &LyricsWindowLaunchArgs) -> Result<Self, String> {
        let bootstrap = IpcSender::<LyricsHandshake>::connect(args.ipc_endpoint.clone())
            .map_err(|error| format!("connect to control window IPC: {error}"))?;
        let (command_sender, command_receiver) = ipc::channel::<LyricsWindowCommand>()
            .map_err(|error| format!("create lyrics command channel: {error}"))?;
        let (event_sender, event_receiver) = ipc::channel::<LyricsWindowEvent>()
            .map_err(|error| format!("create lyrics event channel: {error}"))?;

        bootstrap
            .send(LyricsHandshake {
                nonce: args.nonce,
                process_id: std::process::id(),
                command_sender,
                event_receiver,
            })
            .map_err(|error| format!("send lyrics handshake: {error}"))?;

        Ok(Self {
            command_receiver,
            event_sender,
        })
    }
}

pub fn parse_launch_args<I, S>(args: I) -> Result<Option<LyricsWindowLaunchArgs>, String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let items: Vec<String> = args
        .into_iter()
        .skip(1)
        .map(|value| value.as_ref().to_owned())
        .collect();
    if !items.iter().any(|arg| arg == LYRICS_WINDOW_FLAG) {
        return Ok(None);
    }

    let mut ipc_endpoint = None;
    let mut nonce = None;
    let mut index = 0;
    while index < items.len() {
        match items[index].as_str() {
            LYRICS_WINDOW_FLAG => index += 1,
            IPC_FLAG => {
                let value = items
                    .get(index + 1)
                    .ok_or_else(|| "missing value after --ipc".to_owned())?;
                ipc_endpoint = Some(value.clone());
                index += 2;
            }
            NONCE_FLAG => {
                let value = items
                    .get(index + 1)
                    .ok_or_else(|| "missing value after --nonce".to_owned())?;
                nonce = Some(decode_nonce(value)?);
                index += 2;
            }
            other => {
                return Err(format!("unknown lyrics window argument: {other}"));
            }
        }
    }

    let ipc_endpoint =
        ipc_endpoint.ok_or_else(|| "lyrics window mode requires --ipc <endpoint>".to_owned())?;
    let nonce = nonce.ok_or_else(|| "lyrics window mode requires --nonce <hex>".to_owned())?;
    Ok(Some(LyricsWindowLaunchArgs {
        ipc_endpoint,
        nonce,
    }))
}

pub fn encode_nonce(nonce: SessionNonce) -> String {
    let mut value = String::with_capacity(32);
    for byte in nonce.0 {
        use std::fmt::Write;
        let _ = write!(value, "{byte:02x}");
    }
    value
}

pub fn decode_nonce(input: &str) -> Result<SessionNonce, String> {
    if input.len() != 32 || !input.is_ascii() {
        return Err("lyrics IPC nonce must be 32 hex characters".into());
    }
    let mut bytes = [0u8; 16];
    for (slot, pair) in bytes.iter_mut().zip(input.as_bytes().chunks_exact(2)) {
        let pair = std::str::from_utf8(pair).map_err(|_| "nonce is not ASCII".to_owned())?;
        *slot = u8::from_str_radix(pair, 16)
            .map_err(|_| "nonce contains non-hexadecimal characters".to_owned())?;
    }
    Ok(SessionNonce(bytes))
}

/// Zero-polling async queue bridging blocking IPC receiver threads to NSH's engine executor.
pub struct AsyncQueue<T> {
    state: Mutex<AsyncQueueState<T>>,
}

struct AsyncQueueState<T> {
    items: VecDeque<T>,
    closed: bool,
    waker: Option<Waker>,
}

impl<T> Default for AsyncQueue<T> {
    fn default() -> Self {
        Self {
            state: Mutex::new(AsyncQueueState {
                items: VecDeque::new(),
                closed: false,
                waker: None,
            }),
        }
    }
}

impl<T> AsyncQueue<T> {
    pub fn push(&self, item: T) {
        let waker = {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            state.items.push_back(item);
            state.waker.take()
        };
        if let Some(waker) = waker {
            waker.wake();
        }
    }

    pub fn close(&self) {
        let waker = {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            state.closed = true;
            state.waker.take()
        };
        if let Some(waker) = waker {
            waker.wake();
        }
    }

    pub fn next(self: &Arc<Self>) -> NextItemFuture<T> {
        NextItemFuture {
            queue: Arc::clone(self),
        }
    }
}

pub struct NextItemFuture<T> {
    queue: Arc<AsyncQueue<T>>,
}

impl<T> Future for NextItemFuture<T> {
    type Output = Option<T>;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let mut state = self.queue.state.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(item) = state.items.pop_front() {
            return Poll::Ready(Some(item));
        }
        if state.closed {
            return Poll::Ready(None);
        }
        state.waker = Some(cx.waker().clone());
        Poll::Pending
    }
}

/// Windows Job Object configured with `KILL_ON_JOB_CLOSE` so the lyrics window
/// child process never outlives the control process even on an unexpected exit.
struct ProcessJob {
    handle: HANDLE,
}

// SAFETY: A Win32 Job Object handle is process-wide and safe to send across threads.
unsafe impl Send for ProcessJob {}

impl ProcessJob {
    fn bind(child: &Child) -> Result<Self, String> {
        let handle = unsafe { CreateJobObjectW(None, PCWSTR::null()) }
            .map_err(|error| format!("CreateJobObjectW failed: {error}"))?;
        let job = Self { handle };

        let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        unsafe {
            SetInformationJobObject(
                job.handle,
                JobObjectExtendedLimitInformation,
                (&raw const info).cast(),
                size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )
        }
        .map_err(|error| format!("SetInformationJobObject failed: {error}"))?;

        let process_handle = HANDLE(child.as_raw_handle());
        unsafe { AssignProcessToJobObject(job.handle, process_handle) }
            .map_err(|error| format!("AssignProcessToJobObject failed: {error}"))?;

        Ok(job)
    }
}

impl Drop for ProcessJob {
    fn drop(&mut self) {
        let _ = unsafe { CloseHandle(self.handle) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_normal_launch_without_lyrics_flag() {
        assert_eq!(parse_launch_args(["kg-capture.exe"]).unwrap(), None);
    }

    #[test]
    fn parses_lyrics_window_launch_arguments() {
        let nonce_hex = "ab".repeat(16);
        let parsed = parse_launch_args([
            "kg-capture.exe",
            "--lyrics-window",
            "--ipc",
            "ipc-server-name",
            "--nonce",
            &nonce_hex,
        ])
        .unwrap()
        .expect("should enter lyrics window mode");
        assert_eq!(parsed.ipc_endpoint, "ipc-server-name");
        assert_eq!(parsed.nonce, SessionNonce([0xab; 16]));
    }

    #[test]
    fn rejects_incomplete_lyrics_window_arguments() {
        assert!(parse_launch_args(["kg-capture.exe", "--lyrics-window"]).is_err());
        assert!(
            parse_launch_args([
                "kg-capture.exe",
                "--lyrics-window",
                "--ipc",
                "endpoint",
                "--nonce",
                "short"
            ])
            .is_err()
        );
    }
}
