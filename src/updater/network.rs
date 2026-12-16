//! The operating system's data preference for the default internet connection.
//! Only automatic archive downloads consult it. A missing signal (for example,
//! a Linux host without NetworkManager) leaves normal auto updates enabled.

use std::time::Duration;

const PROBE_TIMEOUT: Duration = Duration::from_secs(2);

pub(super) async fn restricted() -> bool {
    matches!(
        tokio::time::timeout(PROBE_TIMEOUT, default_connection_restricted()).await,
        Ok(Some(true))
    )
}

#[cfg(target_os = "macos")]
async fn default_connection_restricted() -> Option<bool> {
    use std::{ffi::c_void, sync::mpsc};

    use block2::{Block, RcBlock};
    use dispatch2::DispatchQueue;

    #[link(name = "Network", kind = "framework")]
    unsafe extern "C" {
        fn nw_path_monitor_create() -> *mut c_void;
        fn nw_path_monitor_set_queue(monitor: *mut c_void, queue: &DispatchQueue);
        fn nw_path_monitor_set_update_handler(
            monitor: *mut c_void,
            handler: &Block<dyn Fn(*mut c_void)>,
        );
        fn nw_path_monitor_start(monitor: *mut c_void);
        fn nw_path_monitor_cancel(monitor: *mut c_void);
        fn nw_path_is_constrained(path: *mut c_void) -> bool;
        fn nw_release(object: *mut c_void);
    }

    tokio::task::spawn_blocking(|| {
        let queue = DispatchQueue::new("ai.shaman.update.path", None);
        let (send, receive) = mpsc::channel();
        let handler = RcBlock::new(move |path: *mut c_void| {
            // The path is borrowed for the duration of this callback.
            let _ = send.send(unsafe { nw_path_is_constrained(path) });
        });
        // The monitor owns a copy of the block, which captures only the sender.
        // Cancel and release our reference even if no initial path arrives.
        unsafe {
            let monitor = nw_path_monitor_create();
            if monitor.is_null() {
                return None;
            }
            nw_path_monitor_set_queue(monitor, &queue);
            nw_path_monitor_set_update_handler(monitor, &handler);
            nw_path_monitor_start(monitor);
            let result = receive.recv_timeout(PROBE_TIMEOUT).ok();
            nw_path_monitor_cancel(monitor);
            nw_release(monitor);
            result
        }
    })
    .await
    .ok()
    .flatten()
}

#[cfg(windows)]
async fn default_connection_restricted() -> Option<bool> {
    use windows::Networking::Connectivity::{NetworkCostType, NetworkInformation};
    tokio::task::spawn_blocking(|| {
        let profile = NetworkInformation::GetInternetConnectionProfile().ok()?;
        let cost = profile.GetConnectionCost().ok()?;
        Some(
            matches!(
                cost.NetworkCostType().ok(),
                Some(NetworkCostType::Fixed | NetworkCostType::Variable)
            ) || cost.Roaming().unwrap_or(false)
                || cost.OverDataLimit().unwrap_or(false)
                || cost.ApproachingDataLimit().unwrap_or(false)
                || cost.BackgroundDataUsageRestricted().unwrap_or(false),
        )
    })
    .await
    .ok()
    .flatten()
}

#[cfg(target_os = "linux")]
async fn default_connection_restricted() -> Option<bool> {
    let bus = zbus::Connection::system().await.ok()?;
    let manager = zbus::Proxy::new(
        &bus,
        "org.freedesktop.NetworkManager",
        "/org/freedesktop/NetworkManager",
        "org.freedesktop.NetworkManager",
    )
    .await
    .ok()?;
    const NM_METERED_YES: u32 = 1;
    const NM_METERED_GUESS_YES: u32 = 3;
    let metered: u32 = manager.get_property("Metered").await.ok()?;
    Some(matches!(metered, NM_METERED_YES | NM_METERED_GUESS_YES))
}

#[cfg(not(any(target_os = "macos", windows, target_os = "linux")))]
async fn default_connection_restricted() -> Option<bool> {
    None
}
