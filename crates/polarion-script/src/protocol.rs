//! The messages between the parent and its worker: frames of a 4-byte big-endian length and that
//! many bytes of JSON, on the worker's standard input (parent to worker) and standard output
//! (worker to parent). A frame larger than [`MAX_FRAME`] is refused. The parent treats every frame
//! from the worker as untrusted input.

use std::io::{Read, Write};

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use tokio::io::{AsyncRead, AsyncReadExt as _, AsyncWrite, AsyncWriteExt as _};

/// The largest frame either side reads or writes: above the largest call result and script
/// result the limits allow ([`Limits`](crate::Limits)), plus room for the JSON around them.
pub const MAX_FRAME: usize = 32 << 20;

/// What the parent sends.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum ToWorker {
    /// The first frame: what to run.
    Start(Start),
    /// The answer to the worker's [`FromWorker::Call`] with the same id.
    Reply { id: u32, outcome: CallOutcome },
}

/// What the worker runs, and within which limits.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Start {
    pub source: String,
    /// The file name tracebacks and diagnostics show.
    pub script_name: String,
    /// Globals the script can read, by name.
    pub inputs: Map<String, Value>,
    /// The catalog commands the script may call (`area.name`); `None`: all. The modules and stubs
    /// offer only these.
    pub commands: Option<Vec<String>>,
    pub type_check: bool,
    pub interpreter_time_ms: u64,
    pub max_memory: usize,
    pub max_sleep_ms: u64,
    pub max_calls: u32,
}

/// The result of one catalog call.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "camelCase")]
pub enum CallOutcome {
    Ok {
        result: Value,
    },
    /// A command error: its code (`invalid`, `notFound`, `readOnly`, ...) and message.
    Err {
        code: String,
        message: String,
    },
}

/// What the worker sends.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum FromWorker {
    /// Run a catalog command (`area.name`) with its JSON arguments; the parent answers with a
    /// [`ToWorker::Reply`] of the same id. One call at a time.
    Call {
        id: u32,
        command: String,
        args: Value,
    },
    /// Text the script printed.
    Print { text: String },
    /// The end of the run. The last frame.
    Done(End),
}

/// How a run ended.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "end", rename_all = "camelCase")]
pub enum End {
    /// The value of the last expression (`null` for none).
    Complete { result: Value },
    /// A syntax error, or type errors: nothing ran.
    Invalid { diagnostics: String },
    /// An exception the script did not catch.
    Failed {
        /// The Python exception type, e.g. `LookupError`.
        exception: String,
        message: String,
        /// The traceback as Python prints it.
        traceback: String,
        /// The command error the exception came from, when the script let it through.
        command_error: Option<CommandFailure>,
    },
    /// A limit of the interpreter: `time`, `memory`, `calls`, `sleep`, `recursion`.
    Limit { limit: String, message: String },
}

/// A command error, as [`CallOutcome::Err`] gave it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommandFailure {
    pub code: String,
    pub message: String,
}

/// Errors reading or writing a frame.
#[derive(Debug)]
pub enum FrameError {
    Io(std::io::Error),
    /// A frame over [`MAX_FRAME`] bytes, or one to be written that is.
    TooLarge(usize),
    /// Not the JSON of the expected message.
    Invalid(serde_json::Error),
    /// A message out of order (a reply to another call, no start first, an early end).
    Protocol(&'static str),
}

impl std::fmt::Display for FrameError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            FrameError::Io(e) => write!(f, "{e}"),
            FrameError::TooLarge(n) => write!(f, "a frame of {n} bytes is over {MAX_FRAME}"),
            FrameError::Invalid(e) => write!(f, "an invalid frame: {e}"),
            FrameError::Protocol(what) => write!(f, "{what}"),
        }
    }
}

impl std::error::Error for FrameError {}

fn encode(message: &impl Serialize) -> Result<Vec<u8>, FrameError> {
    let body = serde_json::to_vec(message).map_err(FrameError::Invalid)?;
    if body.len() > MAX_FRAME {
        return Err(FrameError::TooLarge(body.len()));
    }
    let mut frame = Vec::with_capacity(4 + body.len());
    frame.extend_from_slice(&(body.len() as u32).to_be_bytes());
    frame.extend_from_slice(&body);
    Ok(frame)
}

fn length(header: [u8; 4]) -> Result<usize, FrameError> {
    let len = u32::from_be_bytes(header) as usize;
    if len > MAX_FRAME {
        return Err(FrameError::TooLarge(len));
    }
    Ok(len)
}

fn decode<T: DeserializeOwned>(body: &[u8]) -> Result<T, FrameError> {
    serde_json::from_slice(body).map_err(FrameError::Invalid)
}

/// Write one frame and flush.
pub fn write_frame(out: &mut impl Write, message: &impl Serialize) -> Result<(), FrameError> {
    out.write_all(&encode(message)?).map_err(FrameError::Io)?;
    out.flush().map_err(FrameError::Io)
}

/// Read one frame; `None` at the end of the stream before a frame started.
pub fn read_frame<T: DeserializeOwned>(input: &mut impl Read) -> Result<Option<T>, FrameError> {
    let mut header = [0; 4];
    match input.read_exact(&mut header) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(FrameError::Io(e)),
    }
    let mut body = vec![0; length(header)?];
    input.read_exact(&mut body).map_err(FrameError::Io)?;
    decode(&body).map(Some)
}

/// [`write_frame`] for the parent's async pipes.
pub async fn write_frame_async(
    out: &mut (impl AsyncWrite + Unpin),
    message: &impl Serialize,
) -> Result<(), FrameError> {
    out.write_all(&encode(message)?)
        .await
        .map_err(FrameError::Io)?;
    out.flush().await.map_err(FrameError::Io)
}

/// [`read_frame`] for the parent's async pipes.
pub async fn read_frame_async<T: DeserializeOwned>(
    input: &mut (impl AsyncRead + Unpin),
) -> Result<Option<T>, FrameError> {
    let mut header = [0; 4];
    match input.read_exact(&mut header).await {
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(FrameError::Io(e)),
    }
    let mut body = vec![0; length(header)?];
    input.read_exact(&mut body).await.map_err(FrameError::Io)?;
    decode(&body).map(Some)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn frames_round_trip() {
        let messages = vec![
            FromWorker::Call {
                id: 7,
                command: "items.get".into(),
                args: json!({"item": "X"}),
            },
            FromWorker::Print {
                text: "hi\n".into(),
            },
            FromWorker::Done(End::Failed {
                exception: "LookupError".into(),
                message: "notFound: X".into(),
                traceback: "Traceback".into(),
                command_error: Some(CommandFailure {
                    code: "notFound".into(),
                    message: "X".into(),
                }),
            }),
        ];
        let mut bytes = Vec::new();
        for m in &messages {
            write_frame(&mut bytes, m).unwrap();
        }
        let mut input = bytes.as_slice();
        for m in &messages {
            assert_eq!(&read_frame::<FromWorker>(&mut input).unwrap().unwrap(), m);
        }
        assert!(read_frame::<FromWorker>(&mut input).unwrap().is_none());
    }

    #[test]
    fn oversized_and_malformed_frames_are_refused() {
        let mut input: &[u8] = &(MAX_FRAME as u32 + 1).to_be_bytes();
        assert!(matches!(
            read_frame::<FromWorker>(&mut input),
            Err(FrameError::TooLarge(_))
        ));
        let mut bytes = 5u32.to_be_bytes().to_vec();
        bytes.extend_from_slice(b"{\"ty");
        bytes.push(b'x');
        assert!(matches!(
            read_frame::<FromWorker>(&mut bytes.as_slice()),
            Err(FrameError::Invalid(_))
        ));
        // A frame cut short.
        let mut bytes = 10u32.to_be_bytes().to_vec();
        bytes.extend_from_slice(b"{}");
        assert!(matches!(
            read_frame::<FromWorker>(&mut bytes.as_slice()),
            Err(FrameError::Io(_))
        ));
        // Deep nesting is refused by serde_json's recursion limit, not the stack.
        let deep = format!(
            "{{\"type\":\"print\",\"text\":{}1{}}}",
            "[".repeat(100_000),
            "]".repeat(100_000)
        );
        let mut bytes = (deep.len() as u32).to_be_bytes().to_vec();
        bytes.extend_from_slice(deep.as_bytes());
        assert!(matches!(
            read_frame::<FromWorker>(&mut bytes.as_slice()),
            Err(FrameError::Invalid(_))
        ));
    }

    #[tokio::test]
    async fn async_frames_match_the_sync_ones() {
        let message = ToWorker::Reply {
            id: 1,
            outcome: CallOutcome::Err {
                code: "invalid".into(),
                message: "no".into(),
            },
        };
        let mut sync = Vec::new();
        write_frame(&mut sync, &message).unwrap();
        let mut asynced = Vec::new();
        write_frame_async(&mut asynced, &message).await.unwrap();
        assert_eq!(sync, asynced);
        let back: ToWorker = read_frame_async(&mut asynced.as_slice())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(back, message);
    }
}
