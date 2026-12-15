// Distinct loopback route aliases. Noq keeps the same endpoint and connection IDs.
use super::*;
use leg::*;
use std::sync::atomic::AtomicBool;
use tokio::sync::{Mutex, mpsc};

pub const LAN: usize = 0;
pub const JOIN: usize = 1;
pub const PUNCH: usize = 2;
pub const NEW: usize = 3;
pub const MAX: usize = 32;
pub struct Network {
    pub hub: UdpSocket,
    pub legs: [Leg; 2],
    pub allow: [bool; 4],
    pub traffic: [[usize; 2]; 4],
    pub generation: usize,
    pub queue_peak: usize,
    pub loss: usize,
    pub initial: usize,
    pub cold: bool,
    pub recovery: Option<[u8; 32]>,
    pub used: bool,
    pub login: bool,
    pub listener: bool,
    pub request_count: Arc<AtomicUsize>,
}
pub type Net = Arc<Mutex<Network>>;
impl Network {
    pub async fn new(ids: &[IdentitySigner; 2], case: &str) -> Self {
        let mut net = Self {
            hub: udp().await,
            legs: [Leg::new(&ids[0]).await, Leg::new(&ids[1]).await],
            allow: [true, true, false, false],
            traffic: [[0; 2]; 4],
            generation: 1,
            queue_peak: 0,
            loss: if case == "loss" { 3 } else { 0 },
            initial: 0,
            cold: matches!(
                case,
                "cold" | "retry" | "loss" | "two" | "strict" | "proxy" | "baseline"
            ),
            recovery: Some(random()),
            used: true,
            login: true,
            listener: true,
            request_count: Arc::default(),
        };
        for i in 0..2 {
            net.set(i, 1, 1, if case == "proxy" { [0; 2] } else { [1232; 2] })
                .await;
        }
        assert!(!net.reserve());
        net
    }
    pub fn reserve(&mut self) -> bool {
        if self.used || !self.login {
            return false;
        }
        self.used = true;
        true
    }
    pub async fn set(&mut self, i: usize, a: u8, b: u8, mtu: [usize; 2]) {
        self.legs[i].configure(&self.hub, a, b, mtu).await;
    }
    pub async fn punch(&mut self, secret: [u8; 32]) {
        assert!(self.listener && self.allow[JOIN]);
        let [a, b] = &self.legs;
        assert_eq!(a.observed, Some(a.outer.local_addr().unwrap()));
        assert_eq!(b.observed, Some(b.outer.local_addr().unwrap()));
        // Direction-specific keyed challenges on the reflected sockets, then responses.
        use ring::hmac::*;
        let keys = [0, 1].map(|n| {
            Key::new(
                HMAC_SHA256,
                sign(&Key::new(HMAC_SHA256, &secret), &[n]).as_ref(),
            )
        });
        let (x, y) = (random::<32>(), random::<32>());
        for round in 0..2 {
            let frame = |k: usize, data: &[u8]| {
                let mut f = vec![32 + round];
                f.extend(data);
                f.extend(sign(&keys[k], &f).as_ref());
                f
            };
            let (tx, ty) = if round == 0 {
                (frame(0, &x), frame(1, &y))
            } else {
                (frame(0, &y), frame(1, &x))
            };
            let (p, q) = tokio::join!(send(&a.outer, &b.outer, &tx), send(&b.outer, &a.outer, &ty));
            for (i, m) in [p, q].iter().enumerate() {
                verify(&keys[i], &m[..33], &m[33..]).unwrap();
                assert!(verify(&keys[1 - i], &m[..33], &m[33..]).is_err());
            }
        }
        self.allow[PUNCH] = true;
        println!("simultaneous probes returned on both reflected sockets");
    }
    pub fn cut_login(&mut self) {
        self.login = false;
        self.release();
    }
    pub fn release(&mut self) {
        self.allow[JOIN] = false;
        self.allow[NEW] = false;
        self.recovery = None;
        self.used = false;
        for leg in &mut self.legs {
            leg.cut();
        }
    }
    pub fn lose(&mut self) -> [u8; 32] {
        self.allow = [false; 4];
        self.legs[0].cut();
        assert!(!self.reserve());
        self.recovery.unwrap()
    }
    pub async fn recover(
        &mut self,
        id: &IdentitySigner,
        expected: &IdentitySigner,
        token: [u8; 32],
        elapsed: u64,
    ) -> bool {
        if !self.used || !self.login || self.recovery.is_none() {
            return false;
        }
        if elapsed >= 15000 {
            self.release();
            return false;
        }
        let fresh = Link::prove(id).await;
        if id.fingerprint() != expected.fingerprint() || self.recovery != Some(token) {
            return false;
        }
        self.recovery = Some(random());
        let old = self.legs[0].outer.local_addr().unwrap();
        self.legs[0].control = Some(fresh);
        self.legs[0].outer = udp().await;
        assert_ne!(old, self.legs[0].outer.local_addr().unwrap());
        self.generation += 1;
        self.set(0, 1, 1, [1232; 2]).await;
        self.allow[NEW] = true;
        assert!(!self.reserve());
        true
    }
    pub async fn forward(&mut self, r: usize, from: usize, data: &[u8]) -> bool {
        if !self.allow[r] {
            return false;
        }
        let to = 1 - from;
        assert!(data.len() <= 1200);
        if r == PUNCH {
            assert!(self.listener);
            assert_eq!(
                send(&self.legs[from].outer, &self.legs[to].outer, data).await,
                data
            );
        } else if r == JOIN || r == NEW {
            assert!(self.login && self.used && (r == NEW) == (self.generation == 2));
            let two = std::env::args().any(|arg| arg == "two" || arg == "strict");
            let inner = self.legs[from].carry(&self.hub, true, data).await;
            if self.cold && from == 0 && self.initial < if two { 2 } else { 3 } {
                if two && self.initial == 1 {
                    sleep(ms(5)).await;
                }
                self.initial += 1;
                assert_eq!(inner.len(), 1200);
                println!(
                    "initial #{} inner={} drop={}",
                    self.initial,
                    data.len(),
                    self.loss == self.initial
                );
                if self.loss == self.initial {
                    return false;
                }
            }
            assert_eq!(self.legs[to].carry(&self.hub, false, &inner).await, data);
        } else {
            assert!(self.listener);
        }
        self.traffic[r][0] += 1;
        self.traffic[r][1] += data.len();
        true
    }
    pub fn report(&self) {
        println!(
            "inner packets/bytes {:?} outer UDP packets/bytes WS frames/bytes left={:?} right={:?} queue={}/{} joins={}/1 actions={}",
            self.traffic,
            self.legs[0].counts,
            self.legs[1].counts,
            self.queue_peak,
            MAX,
            self.used as u8,
            self.request_count.load(SeqCst)
        );
    }
}

pub struct Routes {
    pub addr: [SocketAddr; 4],
    jobs: Vec<tokio::task::JoinHandle<()>>,
    pub full: Arc<AtomicBool>,
}
impl Drop for Routes {
    fn drop(&mut self) {
        for j in &self.jobs {
            j.abort()
        }
    }
}
impl Routes {
    pub async fn start(net: Net, ends: [SocketAddr; 2]) -> Self {
        let (tx, mut rx) = mpsc::channel(MAX);
        let mut jobs = vec![];
        let mut addr = [ends[0]; 4];
        let full = Arc::new(AtomicBool::new(false));
        for (r, slot) in addr.iter_mut().enumerate() {
            let sock = Arc::new(udp().await);
            *slot = sock.local_addr().unwrap();
            let tx = tx.clone();
            let full = full.clone();
            jobs.push(tokio::spawn(async move {
                let mut buf = [0; 1600];
                loop {
                    let (n, src) = sock.recv_from(&mut buf).await.unwrap();
                    let Some(from) = ends.iter().position(|&x| x == src) else {
                        continue;
                    };
                    if tx
                        .try_send((r, from, sock.clone(), buf[..n].to_vec(), Instant::now()))
                        .is_err()
                    {
                        full.store(true, SeqCst)
                    }
                }
            }));
        }
        jobs.push(tokio::spawn(async move {
            while let Some((r, from, sock, data, at)) = rx.recv().await {
                let mut n = net.lock().await;
                n.queue_peak = n.queue_peak.max(rx.len().saturating_add(1).min(MAX));
                if at.elapsed() < ms(500) && n.forward(r, from, &data).await {
                    sock.send_to(&data, ends[1 - from]).await.unwrap();
                }
            }
        }));
        Self { addr, jobs, full }
    }
}
