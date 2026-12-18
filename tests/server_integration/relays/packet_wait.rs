//! Drive packet waits and individual accepts independently over loopback.
use super::{
    Duration, Message, RelaySocket, ServerMessage, SinkExt, StreamExt, TestServer, challenge,
    dialling::answer_as_a_relay, heard, relay_timings, scripted_relay, timeout,
};
use shaman_relay_protocol::v3::{
    Frame, PacketRefusal, RelayMessage as R, ServerMessage as S, Token,
};
use tokio::sync::mpsc;

const PROMPT: Duration = Duration::from_secs(2);

enum Request {
    Wait(RelaySocket),
    Accept(Token<32>, RelaySocket),
}

async fn reply(socket: &mut RelaySocket, reply: R) {
    socket
        .send(Message::Text(reply.encode().unwrap().into()))
        .await
        .unwrap();
}

struct PacketRelay {
    server: TestServer,
    address: String,
    requests: mpsc::UnboundedReceiver<Request>,
    listener: tokio::task::JoinHandle<()>,
}

impl PacketRelay {
    async fn start(channel: &str) -> Self {
        let (tx, requests) = mpsc::unbounded_channel();
        let (address, listener) = scripted_relay(move |mut socket, named, _| {
            let tx = tx.clone();
            async move {
                if !matches!(
                    challenge(&mut socket, &named).await,
                    Some(ServerMessage::Proof { .. })
                ) {
                    return;
                }
                reply(
                    &mut socket,
                    R::Proven {
                        login: Some(shaman_relay_protocol::Account {
                            provider: "scripted".into(),
                            username: "octocat".into(),
                        }),
                        packets: true,
                    },
                )
                .await;
                let Some(Ok(Message::Text(text))) = socket.next().await else {
                    return;
                };
                let request = match S::decode(&text) {
                    Ok(S::PacketWait) => Request::Wait(socket),
                    Ok(S::PacketAccept { join }) => Request::Accept(join, socket),
                    _ => {
                        answer_as_a_relay(&mut socket, serde_json::from_str(&text).unwrap()).await;
                        while heard(&mut socket).await.is_some() {}
                        return;
                    }
                };
                let _ = tx.send(request);
            }
        })
        .await;
        let server = TestServer::with_timings(
            channel,
            relay_timings()
                .with_relay_retry_backoff(Duration::from_secs(60), Duration::from_secs(60)),
        )
        .await;
        server.serve().await;
        server.client.add_relay(address.clone()).await.unwrap();
        server.client.begin_relay_login(&address).await.unwrap();
        server.client.follow_relay_login(&address).await.unwrap();
        server
            .client
            .set_relay_serve_through(&address, true)
            .await
            .unwrap();
        Self {
            server,
            address,
            requests,
            listener,
        }
    }

    async fn next(&mut self) -> Request {
        timeout(PROMPT, self.requests.recv())
            .await
            .expect("prompt packet request")
            .unwrap()
    }

    async fn wait(&mut self) -> RelaySocket {
        let Request::Wait(mut wait) = self.next().await else {
            panic!("expected packet wait")
        };
        reply(&mut wait, R::PacketWaiting).await;
        wait
    }

    async fn reach(&mut self, wait: &mut RelaySocket, n: u8) -> RelaySocket {
        reply(
            wait,
            R::PacketReach {
                join: Token([n; 32]),
            },
        )
        .await;
        let Request::Accept(join, socket) = self.next().await else {
            panic!("the packet wait was replaced")
        };
        assert!(join == Token([n; 32]));
        socket
    }

    async fn shutdown(self) {
        self.server.shutdown().await;
        self.listener.abort();
    }
}

#[tokio::test]
async fn a_refused_accept_keeps_the_wait_and_a_slow_accept_does_not_stall_it() {
    let mut relay = PacketRelay::start("packet-wait-accept").await;
    let mut wait = relay.wait().await;
    let mut refused = relay.reach(&mut wait, 1).await;
    reply(
        &mut refused,
        R::PacketRefused {
            reason: PacketRefusal::InvalidHandle,
        },
    )
    .await;
    assert!(
        timeout(PROMPT, heard(&mut refused))
            .await
            .unwrap()
            .is_none()
    );
    let mut slow = relay.reach(&mut wait, 2).await;
    wait.send(Message::Ping(vec![7].into())).await.unwrap();
    assert!(matches!(
        timeout(PROMPT, wait.next()).await.expect("wait answers keepalives during an accept"),
        Some(Ok(Message::Pong(payload))) if payload.as_ref() == [7]
    ));
    let mut next = relay.reach(&mut wait, 3).await;
    relay
        .server
        .client
        .set_relay_serve_through(&relay.address, false)
        .await
        .unwrap();
    for socket in [&mut slow, &mut next, &mut wait] {
        assert!(
            timeout(PROMPT, heard(socket))
                .await
                .expect("withdrawal cancels pending work")
                .is_none()
        );
    }
    relay.shutdown().await;
}

#[tokio::test]
async fn retry_now_and_fresh_login_each_wake_a_backed_off_packet_wait() {
    let mut relay = PacketRelay::start("packet-wait-retry").await;
    let mut wait = relay.wait().await;
    for fresh_login in [false, true] {
        // Observe the far end closing before requesting a retry. The injected
        // minimum delay is 30 seconds, well beyond the prompt deadline.
        wait.close(None).await.unwrap();
        assert!(timeout(PROMPT, heard(&mut wait)).await.unwrap().is_none());
        assert!(relay.requests.try_recv().is_err());
        let client = &relay.server.client;
        if fresh_login {
            client.begin_relay_login(&relay.address).await.unwrap();
            client.follow_relay_login(&relay.address).await.unwrap();
        } else {
            // Choosing the same relay again retries without changing the wait.
            client
                .set_relay_serve_through(&relay.address, true)
                .await
                .unwrap();
        }
        wait = relay.wait().await;
    }
    relay.shutdown().await;
}
