//! Shared cancellation/peer-stop racing and streaming `http_body::Body` pump used by
//! both the HTTP/3 client upload task and server response writer.

use std::{
    future::{Future, poll_fn},
    pin::{Pin, pin},
};

use bytes::Bytes;
use h3::{error::Code, quic::StreamId};
use http::HeaderMap;
use tokio::sync::{mpsc, watch};

use crate::http3::H3StreamEvent;

/// Outcome of racing an async HTTP/3 operation against local cancellation and peer `STOP_SENDING`.
pub(crate) enum RaceOutcome<T> {
    Completed(T),
    Cancelled(Code),
    PeerStopped(Code),
}

/// Optional local cancellation watcher (`Some` for client uploads, `None` for server responses).
pub(crate) struct OptionalCancel<'a>(pub(crate) Option<&'a mut watch::Receiver<Option<Code>>>);

impl OptionalCancel<'_> {
    fn current_code(&self) -> Option<Code> {
        self.0.as_ref().and_then(|rx| *rx.borrow())
    }

    async fn wait_cancelled(&mut self) -> Code {
        match self.0.as_mut() {
            Some(rx) => match rx.changed().await {
                Ok(()) => (*rx.borrow()).unwrap_or(Code::H3_REQUEST_CANCELLED),
                Err(_) => Code::H3_REQUEST_CANCELLED,
            },
            None => std::future::pending().await,
        }
    }
}

/// Races `fut` against optional local cancellation and a peer `noq::Stopped` watcher.
pub(crate) async fn race_stop<F, T, S>(
    cancel: &mut OptionalCancel<'_>,
    stopped: &mut Pin<&mut S>,
    fut: F,
) -> RaceOutcome<T>
where
    F: Future<Output = T>,
    S: Future<Output = Result<Option<noq::VarInt>, noq::StoppedError>>,
{
    if let Some(code) = cancel.current_code() {
        return RaceOutcome::Cancelled(code);
    }
    tokio::select! {
        biased;
        code = cancel.wait_cancelled() => RaceOutcome::Cancelled(code),
        res = stopped.as_mut() => match res {
            Ok(Some(var_int)) => RaceOutcome::PeerStopped(Code::from(var_int.into_inner())),
            _ => RaceOutcome::Cancelled(Code::H3_REQUEST_CANCELLED),
        },
        output = fut => RaceOutcome::Completed(output),
    }
}

/// Common send-stream operations shared by client upload and server response guards.
pub(crate) trait H3SendHalf {
    fn stream_id(&self) -> StreamId;
    fn observer(&self) -> Option<&mpsc::Sender<H3StreamEvent>>;
    fn send_data(
        &mut self,
        chunk: Bytes,
    ) -> impl Future<Output = Result<(), h3::error::StreamError>>;
    fn send_trailers(
        &mut self,
        trailers: HeaderMap,
    ) -> impl Future<Output = Result<(), h3::error::StreamError>>;
    fn finish(&mut self) -> impl Future<Output = Result<(), h3::error::StreamError>>;
    fn reset(&mut self, code: Code);
}

fn emit_peer_stop(send: &impl H3SendHalf, code: Code) {
    if let Some(obs) = send.observer() {
        let _ = obs.try_send(H3StreamEvent::PeerStoppedSending {
            stream_id: send.stream_id(),
            code,
        });
    }
}

fn handle_stream_err(send: &mut impl H3SendHalf, err: h3::error::StreamError) {
    let code = match err {
        h3::error::StreamError::RemoteTerminate { code, .. } => {
            emit_peer_stop(send, code);
            code
        }
        _ => Code::H3_REQUEST_CANCELLED,
    };
    send.reset(code);
}

/// Streams frames from `body` into `send` in bounded chunks without whole-body buffering,
/// racing every pull, write, trailer, and finish against `cancel` and `stopped`.
///
/// Returns `true` if `send.finish()` completed cleanly, or `false` if the stream was reset
/// or stopped early.
pub(crate) async fn pump_body_frames<S, B, StopFut>(
    send: &mut S,
    body: B,
    cancel: &mut OptionalCancel<'_>,
    stopped: &mut Pin<&mut StopFut>,
    max_chunk_bytes: usize,
    duplicate_trailer_code: Code,
) -> bool
where
    S: H3SendHalf,
    B: http_body::Body<Data = Bytes>,
    StopFut: Future<Output = Result<Option<noq::VarInt>, noq::StoppedError>>,
{
    let mut body = pin!(body);
    let mut trailers_sent = false;

    loop {
        let next_frame =
            match race_stop(cancel, stopped, poll_fn(|cx| body.as_mut().poll_frame(cx))).await {
                RaceOutcome::Completed(frame) => frame,
                RaceOutcome::Cancelled(code) => {
                    send.reset(code);
                    return false;
                }
                RaceOutcome::PeerStopped(code) => {
                    emit_peer_stop(send, code);
                    send.reset(code);
                    return false;
                }
            };

        match next_frame {
            Some(Ok(frame)) => match frame.into_data() {
                Ok(mut data) => {
                    while !data.is_empty() {
                        let piece = data.split_to(data.len().min(max_chunk_bytes));
                        match race_stop(cancel, stopped, send.send_data(piece)).await {
                            RaceOutcome::Completed(Ok(())) => {}
                            RaceOutcome::Completed(Err(err)) => {
                                handle_stream_err(send, err);
                                return false;
                            }
                            RaceOutcome::Cancelled(code) => {
                                send.reset(code);
                                return false;
                            }
                            RaceOutcome::PeerStopped(code) => {
                                emit_peer_stop(send, code);
                                send.reset(code);
                                return false;
                            }
                        }
                    }
                }
                Err(frame) => {
                    if let Ok(trailers) = frame.into_trailers() {
                        if trailers_sent {
                            send.reset(duplicate_trailer_code);
                            return false;
                        }
                        trailers_sent = true;
                        match race_stop(cancel, stopped, send.send_trailers(trailers)).await {
                            RaceOutcome::Completed(Ok(())) => {}
                            RaceOutcome::Completed(Err(err)) => {
                                handle_stream_err(send, err);
                                return false;
                            }
                            RaceOutcome::Cancelled(code) => {
                                send.reset(code);
                                return false;
                            }
                            RaceOutcome::PeerStopped(code) => {
                                emit_peer_stop(send, code);
                                send.reset(code);
                                return false;
                            }
                        }
                    }
                }
            },
            Some(Err(_body_err)) => {
                send.reset(Code::H3_REQUEST_CANCELLED);
                return false;
            }
            None => match race_stop(cancel, stopped, send.finish()).await {
                RaceOutcome::Completed(Ok(())) => return true,
                RaceOutcome::Completed(Err(err)) => {
                    handle_stream_err(send, err);
                    return false;
                }
                RaceOutcome::Cancelled(code) => {
                    send.reset(code);
                    return false;
                }
                RaceOutcome::PeerStopped(code) => {
                    emit_peer_stop(send, code);
                    send.reset(code);
                    return false;
                }
            },
        }
    }
}
