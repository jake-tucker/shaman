//! A relay standing between a Server and the Serving listener it is paired
//! with, so a test sees each connection the Pairing opens and can take the
//! route offline, or have it take connections and answer nothing, as a machine
//! that is off or that accepts and then says nothing would.

use tokio::time::timeout;

use super::PROGRESS_DEADLINE;

/// A route to one Serving listener on this machine's loopback, counting the
/// connections it opens and carries.
pub struct ObservedTcpProxy {
    pub address: std::net::SocketAddr,
    target: tokio::sync::watch::Sender<std::net::SocketAddr>,
    active_connections: tokio::sync::watch::Receiver<usize>,
    opened_connections: tokio::sync::watch::Receiver<usize>,
    online: tokio::sync::watch::Sender<bool>,
    hold: tokio::sync::watch::Sender<bool>,
    delaying: tokio::sync::watch::Sender<bool>,
    stalled: tokio::sync::watch::Sender<bool>,
    losing: tokio::sync::watch::Sender<bool>,
    /// Ends every connection open whose place among those opened is past
    /// what it holds.
    cut: tokio::sync::watch::Sender<usize>,
    /// How many bytes the route has carried back from its target, over
    /// every connection.
    answered: std::sync::Arc<std::sync::atomic::AtomicU64>,
    /// How many bytes its target answered that the route lost on the way
    /// back, over every connection.
    lost: tokio::sync::watch::Receiver<u64>,
    /// When set, forwards at most this many bytes from the next answer chunk
    /// before closing the connection mid-answer.
    cut_mid_answer: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    /// Signalled once a connection was cut mid-answer.
    mid_answer_cut: tokio::sync::watch::Receiver<bool>,
    task: tokio::task::JoinHandle<()>,
}

impl ObservedTcpProxy {
    pub async fn start(target: std::net::SocketAddr) -> Self {
        let listener = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
            .await
            .expect("bind observed Pairing route");
        let address = listener.local_addr().expect("read observed Pairing route");
        let (active, active_connections) = tokio::sync::watch::channel(0_usize);
        let (opened, opened_connections) = tokio::sync::watch::channel(0_usize);
        let (online, online_rx) = tokio::sync::watch::channel(true);
        let (hold, hold_rx) = tokio::sync::watch::channel(false);
        let (delaying, delaying_rx) = tokio::sync::watch::channel(false);
        let (stalled, stalled_rx) = tokio::sync::watch::channel(false);
        let (losing, losing_rx) = tokio::sync::watch::channel(false);
        let (cut, cut_rx) = tokio::sync::watch::channel(usize::MAX);
        let answered = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
        let counting = answered.clone();
        let (losses, lost) = tokio::sync::watch::channel(0_u64);
        let cut_mid_answer = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let cutting_mid = cut_mid_answer.clone();
        let (mid_cut_tx, mid_answer_cut) = tokio::sync::watch::channel(false);
        let (target, target_rx) = tokio::sync::watch::channel(target);
        let task = tokio::spawn(async move {
            // A held connection is kept open and never forwarded, so a dialer
            // waits on it exactly as it would on a machine that accepts and
            // then says nothing.
            let mut held = Vec::new();
            let mut returning = online_rx.clone();
            loop {
                let accepted = tokio::select! {
                    accepted = listener.accept() => accepted,
                    // A route that comes back lets go of what it held, as a
                    // machine answering again knows nothing of what was
                    // dialled while it was silent.
                    changed = returning.changed() => {
                        if changed.is_err() {
                            break;
                        }
                        if *returning.borrow_and_update() {
                            held.clear();
                        }
                        continue;
                    }
                };
                let Ok((mut inbound, _)) = accepted else {
                    break;
                };
                // Both ends send without delay, and so does the route.
                let _ = inbound.set_nodelay(true);
                opened.send_modify(|count| *count += 1);
                let place = *opened.borrow();
                if *stalled_rx.borrow() {
                    held.push(inbound);
                    continue;
                }
                if !*online_rx.borrow() {
                    if *hold_rx.borrow() {
                        held.push(inbound);
                    }
                    continue;
                }
                active.send_modify(|count| *count += 1);
                let active = active.clone();
                let mut online = online_rx.clone();
                let mut stalled = stalled_rx.clone();
                let losing = losing_rx.clone();
                let counting = counting.clone();
                let losses = losses.clone();
                let cutting_mid = cutting_mid.clone();
                let mid_cut_tx = mid_cut_tx.clone();
                let mut cut = cut_rx.clone();
                cut.borrow_and_update();
                let mut delaying = delaying_rx.clone();
                let mut targets = target_rx.clone();
                let target = *targets.borrow_and_update();
                tokio::spawn(async move {
                    // A connection opened while the route delays is carried
                    // once the delay ends, unless the route goes offline
                    // first.
                    let delayed = tokio::select! {
                        delayed = delaying.wait_for(|delaying| !*delaying) => delayed.is_ok(),
                        _ = online.wait_for(|online| !*online) => false,
                    };
                    if !delayed {
                        active.send_modify(|count| *count = count.saturating_sub(1));
                        return;
                    }
                    // A connection whose target the route has turned from
                    // before reaching it is given up, as that target has
                    // likely stopped: Windows takes seconds to say nothing
                    // listens at a port, and whoever dialled the route would
                    // wait on it all the while.
                    let dialled = tokio::select! {
                        biased;
                        _ = targets.changed() => None,
                        dialled = tokio::net::TcpStream::connect(target) => dialled.ok(),
                    };
                    if let Some(mut outbound) = dialled {
                        let _ = outbound.set_nodelay(true);
                        let mut stall = false;
                        {
                            let transfer = carry(
                                &mut inbound,
                                &mut outbound,
                                losing,
                                &counting,
                                &losses,
                                &cutting_mid,
                                &mid_cut_tx,
                            );
                            tokio::pin!(transfer);
                            loop {
                                tokio::select! {
                                    _ = &mut transfer => break,
                                    changed = online.changed() => {
                                        if changed.is_err() || !*online.borrow() {
                                            break;
                                        }
                                    }
                                    changed = stalled.changed() => {
                                        if changed.is_ok() && *stalled.borrow() {
                                            stall = true;
                                            break;
                                        }
                                    }
                                    changed = cut.changed() => {
                                        if changed.is_err() || place > *cut.borrow() {
                                            break;
                                        }
                                    }
                                }
                            }
                        }
                        // A stalled connection stays open and carries
                        // nothing until the stall ends or the route goes
                        // offline.
                        while stall && *online.borrow() && *stalled.borrow() {
                            tokio::select! {
                                changed = online.changed() => if changed.is_err() { break },
                                changed = stalled.changed() => if changed.is_err() { break },
                            }
                        }
                    }
                    active.send_modify(|count| *count = count.saturating_sub(1));
                });
            }
        });
        Self {
            address,
            target,
            active_connections,
            opened_connections,
            online,
            hold,
            delaying,
            stalled,
            losing,
            cut,
            answered,
            lost,
            cut_mid_answer,
            mid_answer_cut,
            task,
        }
    }

    /// Carries every connection opened from now on to `target` instead, as a
    /// machine that came back at another address behind the same name would
    /// be reached. One opened before goes on to the target it was opened for,
    /// or, where it has yet to reach it — delayed, or still dialling — ends.
    pub fn retarget(&self, target: std::net::SocketAddr) {
        self.target.send_replace(target);
    }

    /// Keeps every connection open and carries nothing more over it, as a
    /// machine that falls silent mid-conversation would, and takes new ones
    /// and answers nothing. Going offline then online again ends the stall,
    /// and going online drops the new ones it held.
    pub async fn stall(&mut self) {
        self.stalled.send_replace(true);
    }

    /// Holds every connection opened from now on, carrying nothing, while
    /// `delaying`, and then carries it as any other — as a machine slow to
    /// answer would be reached. Connections already carried go on as they
    /// were.
    pub fn delay(&self, delaying: bool) {
        self.delaying.send_replace(delaying);
    }

    /// Accepts connections and answers nothing, so a dialer's own budget is
    /// the only thing that ends the attempt while it lasts. Going online
    /// again ends it, dropping the connections it held.
    pub async fn swallow_connections(&mut self) {
        self.hold.send_replace(true);
        self.set_online(false).await;
    }

    /// Carries what is asked over every connection, open or new, and loses
    /// every answer on its way back, as a machine whose replies stop getting
    /// through would — so what is asked is done there, and nothing of it is
    /// heard. Going online again ends it.
    pub fn lose_answers(&mut self) {
        self.losing.send_replace(true);
    }

    pub async fn set_online(&mut self, online: bool) {
        if online {
            self.stalled.send_replace(false);
            self.hold.send_replace(false);
            self.losing.send_replace(false);
        }
        self.online.send_replace(online);
        if !online {
            self.wait_for_connections(0).await;
        }
    }

    /// Ends every connection still open of those opened after the first
    /// `opened`, as their own ends dropping them would, leaving the rest and
    /// any opened from now on alone.
    pub fn cut_opened_after(&self, opened: usize) {
        self.cut.send_replace(opened);
    }

    /// How many connections are open over the route just now.
    pub fn connections(&self) -> usize {
        *self.active_connections.borrow()
    }

    /// How many bytes the route has carried back from its target so far.
    pub fn answered_bytes(&self) -> u64 {
        self.answered.load(std::sync::atomic::Ordering::Acquire)
    }

    /// Waits until the route has carried nothing back from its target for
    /// `quiet`, answering with how many bytes it had by then.
    pub async fn wait_until_answers_stop(&self, quiet: std::time::Duration) -> u64 {
        timeout(PROGRESS_DEADLINE, async {
            let mut answered = self.answered_bytes();
            loop {
                tokio::time::sleep(quiet).await;
                let now = self.answered_bytes();
                if now == answered {
                    return now;
                }
                answered = now;
            }
        })
        .await
        .expect("what the route carries back stops")
    }

    /// Waits until the route has lost at least one answer its target gave,
    /// so what was asked there was done and answered.
    pub async fn wait_for_lost_answer(&mut self) {
        timeout(PROGRESS_DEADLINE, self.lost.wait_for(|lost| *lost > 0))
            .await
            .expect("the route loses an answer")
            .expect("the route carries on");
    }

    /// Arms a one-shot cut on the next answer carried back from the target:
    /// forwards at most `bytes` of that answer so the connecting side receives
    /// a partial response, then drops the connection mid-answer.
    pub fn cut_mid_answer_after(&self, bytes: usize) {
        assert!(bytes > 0, "mid-answer cut requires at least one byte");
        self.cut_mid_answer
            .store(bytes, std::sync::atomic::Ordering::Release);
    }

    /// Waits until a connection armed with [`Self::cut_mid_answer_after`] has
    /// been cut mid-answer.
    pub async fn wait_for_mid_answer_cut(&mut self) {
        timeout(PROGRESS_DEADLINE, self.mid_answer_cut.wait_for(|cut| *cut))
            .await
            .expect("the route cuts an answer mid-flight")
            .expect("the route carries on");
    }

    pub fn opened_connections(&self) -> usize {
        *self.opened_connections.borrow()
    }

    pub async fn wait_for_opened_connections(&mut self, expected: usize) {
        wait_for_counter(
            &mut self.opened_connections,
            expected,
            |actual, expected| actual >= expected,
            "open at least",
        )
        .await;
    }

    /// Waits until at least `expected` connections are open over the route
    /// at once.
    pub async fn wait_for_connections_at_least(&mut self, expected: usize) {
        wait_for_counter(
            &mut self.active_connections,
            expected,
            |actual, expected| actual >= expected,
            "hold at least",
        )
        .await;
    }

    pub async fn wait_for_connections(&mut self, expected: usize) {
        wait_for_counter(
            &mut self.active_connections,
            expected,
            |actual, expected| actual == expected,
            "settle at",
        )
        .await;
    }
}

/// Carries bytes both ways between `inbound` and `outbound` until either
/// side ends, dropping what `outbound` answers while `losing` holds, counting
/// into `answered` what it passes back and into `lost` what it drops.
async fn carry(
    inbound: &mut tokio::net::TcpStream,
    outbound: &mut tokio::net::TcpStream,
    losing: tokio::sync::watch::Receiver<bool>,
    answered: &std::sync::atomic::AtomicU64,
    lost: &tokio::sync::watch::Sender<u64>,
    cut_mid_answer: &std::sync::atomic::AtomicUsize,
    mid_cut_tx: &tokio::sync::watch::Sender<bool>,
) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let (mut asked, mut answered_to) = inbound.split();
    let (mut answering, mut asked_of) = outbound.split();
    // What is asked ending ends no answer still on its way: the far side is
    // told nothing more is coming, and the answers carry on until it ends.
    let up = async {
        let _ = tokio::io::copy(&mut asked, &mut asked_of).await;
        let _ = asked_of.shutdown().await;
        std::future::pending::<()>().await;
    };
    let down = async {
        let mut buffer = vec![0_u8; 16 * 1024];
        loop {
            let read = answering.read(&mut buffer).await?;
            if read == 0 {
                return Ok::<_, std::io::Error>(());
            }
            if *losing.borrow() {
                lost.send_modify(|lost| *lost += read as u64);
            } else {
                let limit = cut_mid_answer.swap(0, std::sync::atomic::Ordering::AcqRel);
                if limit > 0 {
                    let prefix = read.min(limit);
                    let _ = answered_to.write_all(&buffer[..prefix]).await;
                    answered.fetch_add(prefix as u64, std::sync::atomic::Ordering::AcqRel);
                    let _ = mid_cut_tx.send(true);
                    return Ok::<_, std::io::Error>(());
                }
                answered_to.write_all(&buffer[..read]).await?;
                answered.fetch_add(read as u64, std::sync::atomic::Ordering::AcqRel);
            }
        }
    };
    tokio::select! {
        _ = up => {}
        _ = down => {}
    }
}

async fn wait_for_counter(
    counter: &mut tokio::sync::watch::Receiver<usize>,
    expected: usize,
    reached: fn(usize, usize) -> bool,
    description: &str,
) {
    timeout(PROGRESS_DEADLINE, async {
        loop {
            if reached(*counter.borrow(), expected) {
                return;
            }
            counter
                .changed()
                .await
                .expect("observed Pairing route remains open");
        }
    })
    .await
    .unwrap_or_else(|_| panic!("Pairing route should {description} {expected} connections"));
}

impl Drop for ObservedTcpProxy {
    fn drop(&mut self) {
        self.task.abort();
    }
}
