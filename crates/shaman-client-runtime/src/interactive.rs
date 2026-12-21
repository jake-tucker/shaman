//! One private SSE response per window or terminal, scoped to its attachment.
use crate::{
    RuntimeEvent,
    spawn::{Arrival, Arrivals},
};
use shaman_client_model::interactive::{Start, Update};
use shaman_managed_client::Administration;
use shaman_protocol::interactive_pairing::*;
use uuid::Uuid;

pub(crate) struct Owner {
    pub id: Uuid,
    sending: bool,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for Owner {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Owner {
    pub fn verify(
        &self,
        local: Administration,
        request: SubmitInteractiveCodeRequest,
        arrivals: Arrivals,
    ) {
        let sending = self.sending;
        tokio::spawn(async move {
            let id = request.owner_id;
            let update = if sending {
                local
                    .submit_interactive_desktop_code(request)
                    .await
                    .map(Update::SenderAnswer)
                    .unwrap_or(Update::Sending(InteractiveDesktopState::Closed {
                        reason: InteractiveDesktopCloseReason::UncertainDelivery,
                    }))
            } else {
                local
                    .submit_interactive_laptop_code(request)
                    .await
                    .map(Update::ReceiverAnswer)
                    .unwrap_or_else(|_| disconnected(false))
            };
            let _ = arrivals.send(Arrival::Answer(RuntimeEvent::Interactive(id, update)));
        });
    }

    // Keep the response alive through cancellation. The sender may already
    // have released bytes and must still hear the serialized outcome.
    pub fn cancel(self, local: Administration, arrivals: Arrivals) {
        tokio::spawn(async move {
            let owner_id = self.id;
            let request = CancelInteractiveRequest { owner_id };
            if self.sending {
                let update = match local.cancel_interactive_desktop(request).await {
                    Ok(answer) => Update::Cancelled(answer),
                    Err(_) => disconnected(true),
                };
                let _ = arrivals.send(Arrival::Answer(RuntimeEvent::Interactive(owner_id, update)));
            } else {
                let _ = local.cancel_interactive_laptop(request).await;
            }
            drop(self);
        });
    }
}

fn disconnected(sending: bool) -> Update {
    if sending {
        Update::Sending(InteractiveDesktopState::Closed {
            reason: InteractiveDesktopCloseReason::Disconnected,
        })
    } else {
        Update::Receiving(InteractiveLaptopState::Closed {
            reason: InteractiveLaptopCloseReason::Disconnected,
        })
    }
}
fn refusal(error: anyhow::Error, sending: bool) -> Update {
    match error.downcast::<shaman_protocol::SessionError>() {
        Ok(error) => Update::Refused {
            sending,
            error: Box::new(error),
        },
        Err(_) => disconnected(sending),
    }
}

pub(crate) fn spawn(local: Administration, start: Start, arrivals: Arrivals) -> Owner {
    let id = start.owner();
    let sending = matches!(start, Start::Send(_));
    let send = move |update| {
        arrivals
            .send(Arrival::Answer(RuntimeEvent::Interactive(id, update)))
            .is_ok()
    };
    let task = tokio::spawn(async move {
        match start {
            Start::Send(request) => {
                let mut stream = match local.open_interactive_desktop(request).await {
                    Ok(stream) => stream,
                    Err(error) => {
                        send(refusal(error, sending));
                        return;
                    }
                };
                while let Some(Ok(state)) = stream.next().await {
                    let done = matches!(state, InteractiveDesktopState::Closed { .. });
                    if !send(Update::Sending(state)) || done {
                        return;
                    }
                }
            }
            Start::Receive(request) => {
                let mut stream = match local.start_interactive_laptop(request).await {
                    Ok(stream) => stream,
                    Err(error) => {
                        send(refusal(error, sending));
                        return;
                    }
                };
                while let Some(Ok(state)) = stream.next().await {
                    let done = matches!(
                        state,
                        InteractiveLaptopState::Closed { .. }
                            | InteractiveLaptopState::Delivered { .. }
                    );
                    if !send(Update::Receiving(state)) || done {
                        return;
                    }
                }
            }
        }
        send(disconnected(sending));
    });
    Owner { id, sending, task }
}
