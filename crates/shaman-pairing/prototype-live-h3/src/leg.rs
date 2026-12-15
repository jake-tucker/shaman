// Both ends of one leg under one lab driver. No public listener, logins or stored keys.
use super::*;
use futures_util::{SinkExt, StreamExt};
use ring::{
    aead::*,
    rand::{SecureRandom, SystemRandom},
};
use shaman_relay_protocol as relay;
use tokio_tungstenite::{
    WebSocketStream,
    tungstenite::{Message, client::IntoClientRequest},
};

pub fn random<const N: usize>() -> [u8; N] {
    let mut r = [0; N];
    SystemRandom::new().fill(&mut r).unwrap();
    r
}
type Ws = WebSocketStream<TcpStream>;
pub struct Link(pub Ws, pub Ws);
impl Link {
    // Every leg traverses a TCP-only forwarding proxy, including for upgrades.
    pub async fn prove(id: &IdentitySigner) -> Self {
        let proxy = TcpListener::bind(LOCAL).await.unwrap();
        let upstream = TcpListener::bind(LOCAL).await.unwrap();
        let addr = proxy.local_addr().unwrap();
        let back = upstream.local_addr().unwrap();
        tokio::spawn(async move {
            let mut a = proxy.accept().await.unwrap().0;
            let mut b = TcpStream::connect(back).await.unwrap();
            a.set_nodelay(true).unwrap();
            b.set_nodelay(true).unwrap();
            let _ = tokio::io::copy_bidirectional(&mut a, &mut b).await;
        });
        let mut req = format!("ws://{addr}/connect")
            .into_client_request()
            .unwrap();
        let hint = id.fingerprint().to_hex();
        req.headers_mut()
            .insert(relay::SERVER_FINGERPRINT_HEADER, hint.parse().unwrap());
        let front = TcpStream::connect(addr).await.unwrap();
        let behind = upstream.accept().await.unwrap().0;
        for socket in [&front, &behind] {
            socket.set_nodelay(true).unwrap();
        }
        #[allow(
            clippy::result_large_err,
            reason = "Tungstenite fixes the upgrade callback error to an HTTP response"
        )]
        let (client, server) = tokio::join!(
            tokio_tungstenite::client_async(req, front),
            tokio_tungstenite::accept_hdr_async(behind, |req: &http::Request<()>, response| {
                assert_eq!(req.headers()[relay::SERVER_FINGERPRINT_HEADER], hint);
                Ok(response)
            })
        );
        let mut link = Self(client.unwrap().0, server.unwrap());
        // Stable logical relay in the transcript. The loopback proxy port is ephemeral.
        let relay = relay::canonical_address("http://127.0.0.1:8080").unwrap();
        let hello = link.pass(true, id.identity().as_bytes()).await;
        let who = relay::decode_identity(&hello).unwrap();
        assert_eq!(who.fingerprint().to_hex(), hint);
        let challenge = random::<32>();
        let nonce = link.pass(false, &challenge).await;
        let sig = relay::sign_proof(id, relay::VERSION, &relay, &nonce).unwrap();
        let proof = link.pass(true, &sig).await;
        relay::verify_proof_for_identity(relay::VERSION, &relay, &who, &challenge, &proof).unwrap();
        assert!(
            relay::verify_proof_for_identity(relay::VERSION, &relay, &who, &random::<32>(), &proof)
                .is_err()
        );
        assert_eq!(link.pass(false, b"proven").await, b"proven");
        link
    }
    pub async fn pass(&mut self, up: bool, b: &[u8]) -> Vec<u8> {
        let (a, z) = if up {
            (&mut self.0, &mut self.1)
        } else {
            (&mut self.1, &mut self.0)
        };
        a.send(Message::binary(b.to_vec())).await.unwrap();
        z.next().await.unwrap().unwrap().into_data().to_vec()
    }
}

struct Direction {
    key: LessSafeKey,
    next: u32,
    seen: Option<u32>,
}
impl Direction {
    fn new(key: &[u8]) -> Self {
        Self {
            key: LessSafeKey::new(UnboundKey::new(&CHACHA20_POLY1305, key).unwrap()),
            next: 0,
            seen: None,
        }
    }
    fn wrap(&mut self, kind: u8, route: [u8; 11], data: &[u8]) -> Vec<u8> {
        let n = self.next;
        assert!(n < 65536);
        self.next += 1;
        let mut h = vec![kind];
        h.extend(route);
        h.extend(n.to_be_bytes());
        let mut body = data.to_vec();
        self.key
            .seal_in_place_append_tag(
                Nonce::try_assume_unique_for_key(&h[4..]).unwrap(),
                Aad::from(&h),
                &mut body,
            )
            .unwrap();
        h.extend(body);
        assert_eq!(h.len(), data.len() + 32);
        h
    }
    fn open(&mut self, kind: u8, route: [u8; 11], packet: &[u8]) -> Option<Vec<u8>> {
        if !(32..=1232).contains(&packet.len()) || packet[0] != kind || packet[1..12] != route {
            return None;
        }
        let n = u32::from_be_bytes(packet[12..16].try_into().unwrap());
        if self.seen.is_some_and(|s| n <= s) {
            return None;
        }
        let mut body = packet[16..].to_vec();
        let data = self
            .key
            .open_in_place(
                Nonce::try_assume_unique_for_key(&packet[4..16]).unwrap(),
                Aad::from(&packet[..16]),
                &mut body,
            )
            .ok()?;
        self.seen = Some(n);
        Some(data.to_vec())
    }
}
struct Format {
    id: u8,
    route: [u8; 11],
    up: Direction,
    down: Direction,
}
impl Format {
    fn receive(&mut self, b: &[u8]) -> Option<Vec<u8>> {
        self.up.open(self.id, self.route, b)
    }
}

pub async fn udp() -> UdpSocket {
    UdpSocket::bind(LOCAL).await.unwrap()
}
pub async fn send(a: &UdpSocket, z: &UdpSocket, data: &[u8]) -> Vec<u8> {
    a.send_to(data, z.local_addr().unwrap()).await.unwrap();
    let mut b = [0; 1600];
    let (n, addr) = z.recv_from(&mut b).await.unwrap();
    assert_eq!(addr, a.local_addr().unwrap());
    b[..n].to_vec()
}
pub struct Leg {
    pub outer: UdpSocket,
    pub control: Option<Link>,
    format: Option<Format>,
    pub late: Vec<u8>,
    pub counts: [usize; 4],
    pub observed: Option<SocketAddr>,
}
impl Leg {
    pub async fn new(id: &IdentitySigner) -> Self {
        Self {
            outer: udp().await,
            control: Some(Link::prove(id).await),
            format: None,
            late: vec![],
            counts: [0; 4],
            observed: None,
        }
    }
    pub fn mode(&self) -> u8 {
        self.format.as_ref().map_or(0, |f| f.id)
    }
    pub fn cut(&mut self) {
        self.control = None;
        self.retire();
    }
    fn retire(&mut self) {
        if let Some(mut f) = self.format.take() {
            self.late = f.up.wrap(f.id, f.route, b"late");
        }
        assert!(self.accept(&self.late.clone()).is_none());
    }
    fn accept(&mut self, b: &[u8]) -> Option<Vec<u8>> {
        self.format.as_mut()?.receive(b)
    }
    pub async fn configure(&mut self, hub: &UdpSocket, client: u8, relay: u8, mtu: [usize; 2]) {
        self.retire();
        let control = self.control.as_mut().unwrap();
        let a = control.pass(true, &[client]).await[0];
        let b = control.pass(false, &[relay]).await[0];
        if a != b || !matches!(a, 1 | 2) {
            return;
        }
        let keys = control.pass(false, &random::<75>()).await;
        let mut f = Format {
            id: a,
            route: keys[..11].try_into().unwrap(),
            up: Direction::new(&keys[11..43]),
            down: Direction::new(&keys[43..]),
        };
        let challenge = random::<32>();
        let mut request = vec![0; 1200];
        request[..32].copy_from_slice(&challenge);
        let packet = f.up.wrap(a + 8, f.route, &request);
        assert_eq!(packet.len(), 1232);
        if mtu[0] < packet.len() {
            println!("probe uplink blocked at {}", mtu[0]);
            return;
        }
        let echo = send(&self.outer, hub, &packet).await;
        let mut broken = echo.clone();
        broken[12] ^= 128;
        assert!(f.up.open(a + 8, f.route, &broken).is_none());
        assert_eq!(f.up.open(a + 8, f.route, &echo).unwrap(), request);
        assert!(f.up.open(a + 8, f.route, &echo).is_none());
        let addr = self.outer.local_addr().unwrap();
        let cookie = random::<32>();
        request[32..64].copy_from_slice(&cookie);
        request[64..66].copy_from_slice(&addr.port().to_be_bytes());
        let answer = f.down.wrap(a + 8, f.route, &request);
        assert_eq!(answer.len(), 1232);
        if mtu[1] < answer.len() {
            println!("probe downlink blocked at {}", mtu[1]);
            return;
        }
        let answer = send(hub, &self.outer, &answer).await;
        let reply = f.down.open(a + 8, f.route, &answer).unwrap();
        assert_eq!(&reply[..32], &challenge);
        assert_eq!(&reply[64..66], &addr.port().to_be_bytes());
        let back = send(&self.outer, hub, &f.up.wrap(a + 8, f.route, &reply[32..64])).await;
        assert_eq!(f.up.open(a + 8, f.route, &back).unwrap(), cookie);
        self.observed = Some(addr);
        self.format = Some(f);
        assert!(self.accept(&self.late.clone()).is_none());
        println!("format={a} probe=1232/1232 return=verified corruption/replay/old=denied");
    }
    pub async fn carry(&mut self, hub: &UdpSocket, up: bool, data: &[u8]) -> Vec<u8> {
        assert!(data.len() <= 1200);
        let control = self.control.as_mut().unwrap();
        if let Some(f) = self.format.as_mut() {
            let (a, b, d) = if up {
                (&self.outer, hub, &mut f.up)
            } else {
                (hub, &self.outer, &mut f.down)
            };
            let packet = d.wrap(f.id, f.route, data);
            let got = send(a, b, &packet).await;
            self.counts[0] += 1;
            self.counts[1] += got.len();
            d.open(f.id, f.route, &got).unwrap()
        } else {
            self.counts[2] += 1;
            self.counts[3] +=
                data.len() + 2 + if up { 4 } else { 0 } + if data.len() >= 126 { 2 } else { 0 };
            control.pass(up, data).await
        }
    }
}
