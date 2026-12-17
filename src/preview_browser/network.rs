//! Cross-platform detection of low-data and metered network connections for
//! automatic managed preview browser installation.
//!
//! Automatic preview browser downloads respect OS-reported network constraints:
//! - Windows: Win32 Network List Manager (`INetworkCostManager::GetCost`)
//! - macOS: `Network.framework` (`nw_path_monitor`, constrained / expensive)
//! - Linux: NetworkManager D-Bus `Metered` property via `zbus`
//!
//! All production callers go through the injectable [`NetworkPolicyProbe`]
//! trait so tests can reproduce low-data, metered, and unrestricted transitions
//! deterministically without touching host networking.

use std::fmt;

use async_trait::async_trait;

/// Kind of OS network constraint that defers automatic preview browser downloads.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum NetworkConstraintKind {
    /// OS Low Data Mode or constrained data path (e.g. macOS Low Data Mode).
    LowData,
    /// Metered, fixed/variable-cost, roaming, or cellular/hotspot connection.
    Metered,
}

impl fmt::Display for NetworkConstraintKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::LowData => f.write_str("low-data"),
            Self::Metered => f.write_str("metered"),
        }
    }
}

/// Whether automatic preview browser downloads are permitted on the current
/// host network connection.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum NetworkPolicy {
    /// Unmetered / unconstrained connection, or no OS metering signal available.
    Unrestricted,
    /// Low-data or metered connection; skip automatic download and point to
    /// explicit setup or an unmetered connection.
    Constrained {
        kind: NetworkConstraintKind,
        reason: String,
    },
}

impl NetworkPolicy {
    pub fn is_constrained(&self) -> bool {
        matches!(self, Self::Constrained { .. })
    }
}

/// Injectable seam for querying whether the host network connection is
/// low-data or metered.
#[async_trait]
pub trait NetworkPolicyProbe: Send + Sync {
    async fn check(&self) -> NetworkPolicy;
}

/// Production [`NetworkPolicyProbe`] querying the operating system's current
/// network metering / low-data state.
#[derive(Clone, Copy, Debug, Default)]
pub struct SystemNetworkPolicyProbe;

impl SystemNetworkPolicyProbe {
    pub fn new() -> Self {
        Self
    }
}

#[async_trait]
impl NetworkPolicyProbe for SystemNetworkPolicyProbe {
    async fn check(&self) -> NetworkPolicy {
        platform::probe_system_network_policy().await
    }
}

/// Static [`NetworkPolicyProbe`] returning a fixed [`NetworkPolicy`], useful
/// for tests and controlled environments.
#[derive(Clone, Debug)]
pub struct FixedNetworkPolicyProbe {
    policy: NetworkPolicy,
}

impl FixedNetworkPolicyProbe {
    pub fn unrestricted() -> Self {
        Self {
            policy: NetworkPolicy::Unrestricted,
        }
    }

    pub fn low_data(reason: impl Into<String>) -> Self {
        Self {
            policy: NetworkPolicy::Constrained {
                kind: NetworkConstraintKind::LowData,
                reason: reason.into(),
            },
        }
    }

    pub fn metered(reason: impl Into<String>) -> Self {
        Self {
            policy: NetworkPolicy::Constrained {
                kind: NetworkConstraintKind::Metered,
                reason: reason.into(),
            },
        }
    }
}

#[async_trait]
impl NetworkPolicyProbe for FixedNetworkPolicyProbe {
    async fn check(&self) -> NetworkPolicy {
        self.policy.clone()
    }
}

// ---------------------------------------------------------------------------
// Pure OS signal classifiers (compiled on every platform for cross-platform
// unit tests).
// ---------------------------------------------------------------------------

#[cfg(any(target_os = "windows", test))]
const NLM_CONNECTION_COST_FIXED: u32 = 0x2;
#[cfg(any(target_os = "windows", test))]
const NLM_CONNECTION_COST_VARIABLE: u32 = 0x4;
#[cfg(any(target_os = "windows", test))]
const NLM_CONNECTION_COST_OVERDATALIMIT: u32 = 0x10000;
#[cfg(any(target_os = "windows", test))]
const NLM_CONNECTION_COST_CONGESTED: u32 = 0x20000;
#[cfg(any(target_os = "windows", test))]
const NLM_CONNECTION_COST_ROAMING: u32 = 0x40000;
#[cfg(any(target_os = "windows", test))]
const NLM_CONNECTION_COST_APPROACHINGDATALIMIT: u32 = 0x80000;

/// Classifies a Win32 `NLM_CONNECTION_COST` bitmask returned by
/// `INetworkCostManager::GetCost`.
#[cfg(any(target_os = "windows", test))]
pub(crate) fn classify_windows_nlm_cost(cost: u32) -> NetworkPolicy {
    const METERED_MASK: u32 = NLM_CONNECTION_COST_FIXED
        | NLM_CONNECTION_COST_VARIABLE
        | NLM_CONNECTION_COST_OVERDATALIMIT
        | NLM_CONNECTION_COST_CONGESTED
        | NLM_CONNECTION_COST_ROAMING
        | NLM_CONNECTION_COST_APPROACHINGDATALIMIT;

    if cost & METERED_MASK == 0 {
        return NetworkPolicy::Unrestricted;
    }

    let detail = if cost & NLM_CONNECTION_COST_ROAMING != 0 {
        "Windows reports the current network connection is roaming"
    } else if cost & NLM_CONNECTION_COST_OVERDATALIMIT != 0 {
        "Windows reports the current metered connection is over its data limit"
    } else if cost & NLM_CONNECTION_COST_APPROACHINGDATALIMIT != 0 {
        "Windows reports the current metered connection is approaching its data limit"
    } else if cost & NLM_CONNECTION_COST_CONGESTED != 0 {
        "Windows reports the current metered connection is congested"
    } else {
        "Windows reports the current network connection is metered"
    };

    NetworkPolicy::Constrained {
        kind: NetworkConstraintKind::Metered,
        reason: detail.to_owned(),
    }
}

/// Classifies macOS `Network.framework` `nw_path_is_constrained` (Low Data
/// Mode) and `nw_path_is_expensive` (cellular / Personal Hotspot).
#[cfg(any(target_os = "macos", test))]
pub(crate) fn classify_macos_path(constrained: bool, expensive: bool) -> NetworkPolicy {
    if constrained {
        NetworkPolicy::Constrained {
            kind: NetworkConstraintKind::LowData,
            reason: "macOS Low Data Mode is enabled on the current network connection".to_owned(),
        }
    } else if expensive {
        NetworkPolicy::Constrained {
            kind: NetworkConstraintKind::Metered,
            reason: "macOS reports the current network connection as expensive (cellular or Personal Hotspot)".to_owned(),
        }
    } else {
        NetworkPolicy::Unrestricted
    }
}

/// Classifies Linux NetworkManager's `Metered` D-Bus property (`NMMetered`):
/// `1` (`NM_METERED_YES`) and `3` (`NM_METERED_GUESS_YES`) are metered;
/// `0` (unknown), `2` (no), and `4` (guess-no) are unrestricted.
#[cfg(any(target_os = "linux", test))]
pub(crate) fn classify_linux_nm_metered(metered: u32) -> NetworkPolicy {
    match metered {
        1 => NetworkPolicy::Constrained {
            kind: NetworkConstraintKind::Metered,
            reason: "NetworkManager reports the current network connection is metered".to_owned(),
        },
        3 => NetworkPolicy::Constrained {
            kind: NetworkConstraintKind::Metered,
            reason: "NetworkManager reports the current network connection is likely metered"
                .to_owned(),
        },
        _ => NetworkPolicy::Unrestricted,
    }
}

// ---------------------------------------------------------------------------
// Platform probes
// ---------------------------------------------------------------------------

#[cfg(target_os = "windows")]
mod platform {
    use std::ffi::c_void;
    use std::ptr;

    use super::{NetworkPolicy, classify_windows_nlm_cost};

    #[repr(C)]
    struct Guid {
        data1: u32,
        data2: u16,
        data3: u16,
        data4: [u8; 8],
    }

    // CLSID_NetworkListManager = {DCB00C01-570F-4A9B-8D69-199FDBA5723B}
    const CLSID_NETWORK_LIST_MANAGER: Guid = Guid {
        data1: 0xDCB0_0C01,
        data2: 0x570F,
        data3: 0x4A9B,
        data4: [0x8D, 0x69, 0x19, 0x9F, 0xDB, 0xA5, 0x72, 0x3B],
    };

    // IID_INetworkCostManager = {DCB00008-570F-4A9B-8D69-199FDBA5723B}
    const IID_INETWORK_COST_MANAGER: Guid = Guid {
        data1: 0xDCB0_0008,
        data2: 0x570F,
        data3: 0x4A9B,
        data4: [0x8D, 0x69, 0x19, 0x9F, 0xDB, 0xA5, 0x72, 0x3B],
    };

    const COINIT_MULTITHREADED: u32 = 0x0;
    const CLSCTX_ALL: u32 = 0x17;
    const S_OK: i32 = 0;
    const S_FALSE: i32 = 1;
    const RPC_E_CHANGED_MODE: i32 = -2_147_417_850; // 0x80010106

    #[repr(C)]
    struct INetworkCostManagerVtbl {
        query_interface: unsafe extern "system" fn(
            *mut INetworkCostManager,
            *const Guid,
            *mut *mut c_void,
        ) -> i32,
        add_ref: unsafe extern "system" fn(*mut INetworkCostManager) -> u32,
        release: unsafe extern "system" fn(*mut INetworkCostManager) -> u32,
        get_cost:
            unsafe extern "system" fn(*mut INetworkCostManager, *mut u32, *const c_void) -> i32,
    }

    #[repr(C)]
    struct INetworkCostManager {
        lp_vtbl: *const INetworkCostManagerVtbl,
    }

    #[link(name = "ole32")]
    unsafe extern "system" {
        fn CoInitializeEx(pv_reserved: *mut c_void, dw_co_init: u32) -> i32;
        fn CoUninitialize();
        fn CoCreateInstance(
            rclsid: *const Guid,
            p_unk_outer: *mut c_void,
            dw_cls_context: u32,
            riid: *const Guid,
            ppv: *mut *mut c_void,
        ) -> i32;
    }

    struct ComInitGuard {
        should_uninitialize: bool,
    }

    impl Drop for ComInitGuard {
        fn drop(&mut self) {
            if self.should_uninitialize {
                // SAFETY: `CoInitializeEx` returned `S_OK` or `S_FALSE` on this thread.
                unsafe { CoUninitialize() };
            }
        }
    }

    struct CostManagerGuard(*mut INetworkCostManager);

    impl Drop for CostManagerGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: `self.0` is a valid `INetworkCostManager` returned by `CoCreateInstance`.
                unsafe {
                    ((*(*self.0).lp_vtbl).release)(self.0);
                }
            }
        }
    }

    pub(super) async fn probe_system_network_policy() -> NetworkPolicy {
        tokio::task::spawn_blocking(probe_windows_nlm_cost)
            .await
            .unwrap_or(NetworkPolicy::Unrestricted)
    }

    fn probe_windows_nlm_cost() -> NetworkPolicy {
        // SAFETY: Standard Win32 COM initialization and `INetworkCostManager::GetCost`
        // call on the current blocking worker thread; both COM init and interface
        // reference are released by RAII guards on every exit path.
        unsafe {
            let init_hr = CoInitializeEx(ptr::null_mut(), COINIT_MULTITHREADED);
            let _com_guard = match init_hr {
                S_OK | S_FALSE => ComInitGuard {
                    should_uninitialize: true,
                },
                RPC_E_CHANGED_MODE => ComInitGuard {
                    should_uninitialize: false,
                },
                hr => {
                    tracing::debug!(
                        hresult = hr,
                        "could not initialize COM for Windows network cost probe"
                    );
                    return NetworkPolicy::Unrestricted;
                }
            };

            let mut raw_mgr: *mut c_void = ptr::null_mut();
            let create_hr = CoCreateInstance(
                &CLSID_NETWORK_LIST_MANAGER,
                ptr::null_mut(),
                CLSCTX_ALL,
                &IID_INETWORK_COST_MANAGER,
                &mut raw_mgr,
            );
            if create_hr < 0 || raw_mgr.is_null() {
                tracing::debug!(
                    hresult = create_hr,
                    "could not instantiate INetworkCostManager for network cost probe"
                );
                return NetworkPolicy::Unrestricted;
            }

            let mgr = CostManagerGuard(raw_mgr.cast::<INetworkCostManager>());
            let mut cost: u32 = 0;
            let cost_hr = ((*(*mgr.0).lp_vtbl).get_cost)(mgr.0, &mut cost, ptr::null());
            if cost_hr < 0 {
                tracing::debug!(
                    hresult = cost_hr,
                    "INetworkCostManager::GetCost failed; assuming unrestricted network"
                );
                return NetworkPolicy::Unrestricted;
            }

            classify_windows_nlm_cost(cost)
        }
    }
}

#[cfg(target_os = "macos")]
mod platform {
    use std::ffi::{CString, c_char, c_void};
    use std::sync::{Arc, Condvar, Mutex};
    use std::time::Duration;

    use super::{NetworkPolicy, classify_macos_path};

    const BLOCK_HAS_COPY_DISPOSE: i32 = 1 << 25;
    const PROBE_TIMEOUT: Duration = Duration::from_millis(500);

    #[repr(C)]
    struct BlockDescriptor {
        reserved: usize,
        size: usize,
        copy: unsafe extern "C" fn(*mut c_void, *const c_void),
        dispose: unsafe extern "C" fn(*mut c_void),
    }

    #[repr(C)]
    struct PathMonitorBlock {
        isa: *const c_void,
        flags: i32,
        reserved: i32,
        invoke: unsafe extern "C" fn(*mut PathMonitorBlock, *mut c_void),
        descriptor: *const BlockDescriptor,
        state: *const PathProbeState,
    }

    struct PathProbeState {
        result: Mutex<Option<(bool, bool)>>,
        ready: Condvar,
    }

    unsafe extern "C" {
        static _NSConcreteStackBlock: c_void;
        fn dispatch_queue_create(label: *const c_char, attr: *const c_void) -> *mut c_void;
        fn dispatch_release(object: *mut c_void);
    }

    #[link(name = "Network", kind = "framework")]
    unsafe extern "C" {
        fn nw_path_monitor_create() -> *mut c_void;
        fn nw_path_monitor_set_queue(monitor: *mut c_void, queue: *mut c_void);
        fn nw_path_monitor_set_update_handler(monitor: *mut c_void, handler: *mut c_void);
        fn nw_path_monitor_start(monitor: *mut c_void);
        fn nw_path_monitor_cancel(monitor: *mut c_void);
        fn nw_path_is_constrained(path: *mut c_void) -> bool;
        fn nw_path_is_expensive(path: *mut c_void) -> bool;
        fn nw_release(obj: *mut c_void);
    }

    unsafe extern "C" fn copy_block(dst: *mut c_void, src: *const c_void) {
        // SAFETY: Called by Apple's Block runtime when copying `PathMonitorBlock`
        // to the heap; we retain an extra `Arc` strong count for the heap copy.
        unsafe {
            let dst = dst.cast::<PathMonitorBlock>();
            let src = src.cast::<PathMonitorBlock>();
            let ptr = (*src).state;
            Arc::increment_strong_count(ptr);
            (*dst).state = ptr;
        }
    }

    unsafe extern "C" fn dispose_block(src: *mut c_void) {
        // SAFETY: Called by Apple's Block runtime when freeing the heap copy
        // created by `copy_block`; balances `Arc::increment_strong_count`.
        unsafe {
            let src = src.cast::<PathMonitorBlock>();
            drop(Arc::from_raw((*src).state));
        }
    }

    unsafe extern "C" fn invoke_block(block: *mut PathMonitorBlock, path: *mut c_void) {
        // SAFETY: `path` is provided by `nw_path_monitor` and `state` is kept
        // alive by the `Arc` owned by the copied block.
        unsafe {
            let constrained = nw_path_is_constrained(path);
            let expensive = nw_path_is_expensive(path);
            let state = &*(*block).state;
            let mut guard = state.result.lock().unwrap_or_else(|e| e.into_inner());
            if guard.is_none() {
                *guard = Some((constrained, expensive));
                state.ready.notify_all();
            }
        }
    }

    static BLOCK_DESCRIPTOR: BlockDescriptor = BlockDescriptor {
        reserved: 0,
        size: std::mem::size_of::<PathMonitorBlock>(),
        copy: copy_block,
        dispose: dispose_block,
    };

    pub(super) async fn probe_system_network_policy() -> NetworkPolicy {
        tokio::task::spawn_blocking(probe_macos_network_path)
            .await
            .unwrap_or(NetworkPolicy::Unrestricted)
    }

    fn probe_macos_network_path() -> NetworkPolicy {
        let state = Arc::new(PathProbeState {
            result: Mutex::new(None),
            ready: Condvar::new(),
        });
        let label = CString::new("ai.shaman.preview-browser.network-probe")
            .expect("static CString contains no NUL");

        // SAFETY: `nw_path_monitor_set_update_handler` copies the stack block via
        // `copy_block` (retaining `Arc`), and `nw_path_monitor_cancel` +
        // `nw_release` release the monitor and its copied block cleanly.
        unsafe {
            let monitor = nw_path_monitor_create();
            if monitor.is_null() {
                return NetworkPolicy::Unrestricted;
            }
            let queue = dispatch_queue_create(label.as_ptr(), std::ptr::null());
            if queue.is_null() {
                nw_release(monitor);
                return NetworkPolicy::Unrestricted;
            }

            let mut block = PathMonitorBlock {
                isa: std::ptr::addr_of!(_NSConcreteStackBlock),
                flags: BLOCK_HAS_COPY_DISPOSE,
                reserved: 0,
                invoke: invoke_block,
                descriptor: &BLOCK_DESCRIPTOR,
                state: Arc::as_ptr(&state),
            };

            nw_path_monitor_set_queue(monitor, queue);
            nw_path_monitor_set_update_handler(
                monitor,
                (&mut block as *mut PathMonitorBlock).cast(),
            );
            nw_path_monitor_start(monitor);

            let observed = {
                let guard = state.result.lock().unwrap_or_else(|e| e.into_inner());
                let (guard, _) = state
                    .ready
                    .wait_timeout_while(guard, PROBE_TIMEOUT, |val| val.is_none())
                    .unwrap_or_else(|e| e.into_inner());
                *guard
            };

            nw_path_monitor_cancel(monitor);
            nw_release(monitor);
            dispatch_release(queue);

            match observed {
                Some((constrained, expensive)) => classify_macos_path(constrained, expensive),
                None => NetworkPolicy::Unrestricted,
            }
        }
    }
}

#[cfg(target_os = "linux")]
mod platform {
    use std::time::Duration;

    use super::{NetworkPolicy, classify_linux_nm_metered};

    const PROBE_TIMEOUT: Duration = Duration::from_millis(500);

    pub(super) async fn probe_system_network_policy() -> NetworkPolicy {
        match tokio::time::timeout(PROBE_TIMEOUT, query_network_manager_metered()).await {
            Ok(Ok(metered)) => classify_linux_nm_metered(metered),
            Ok(Err(error)) => {
                tracing::debug!(
                    %error,
                    "NetworkManager D-Bus metered probe unavailable; assuming unrestricted network"
                );
                NetworkPolicy::Unrestricted
            }
            Err(_) => {
                tracing::debug!(
                    "NetworkManager D-Bus metered probe timed out; assuming unrestricted network"
                );
                NetworkPolicy::Unrestricted
            }
        }
    }

    async fn query_network_manager_metered() -> zbus::Result<u32> {
        let connection = zbus::Connection::system().await?;
        let proxy = zbus::Proxy::new(
            &connection,
            "org.freedesktop.NetworkManager",
            "/org/freedesktop/NetworkManager",
            "org.freedesktop.NetworkManager",
        )
        .await?;
        proxy.get_property::<u32>("Metered").await
    }
}

#[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "linux")))]
mod platform {
    use super::NetworkPolicy;

    pub(super) async fn probe_system_network_policy() -> NetworkPolicy {
        NetworkPolicy::Unrestricted
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_nlm_cost_classification_covers_unrestricted_and_metered_flags() {
        assert_eq!(classify_windows_nlm_cost(0x0), NetworkPolicy::Unrestricted);
        assert_eq!(classify_windows_nlm_cost(0x1), NetworkPolicy::Unrestricted);

        for cost in [
            NLM_CONNECTION_COST_FIXED,
            NLM_CONNECTION_COST_VARIABLE,
            NLM_CONNECTION_COST_OVERDATALIMIT,
            NLM_CONNECTION_COST_CONGESTED,
            NLM_CONNECTION_COST_ROAMING,
            NLM_CONNECTION_COST_APPROACHINGDATALIMIT,
            NLM_CONNECTION_COST_FIXED | NLM_CONNECTION_COST_ROAMING,
        ] {
            let policy = classify_windows_nlm_cost(cost);
            assert!(
                matches!(
                    policy,
                    NetworkPolicy::Constrained {
                        kind: NetworkConstraintKind::Metered,
                        ..
                    }
                ),
                "expected metered for cost {cost:#x}, got {policy:?}"
            );
        }
    }

    #[test]
    fn macos_path_classification_distinguishes_low_data_and_expensive() {
        assert_eq!(
            classify_macos_path(false, false),
            NetworkPolicy::Unrestricted
        );
        assert!(matches!(
            classify_macos_path(true, false),
            NetworkPolicy::Constrained {
                kind: NetworkConstraintKind::LowData,
                ..
            }
        ));
        assert!(matches!(
            classify_macos_path(true, true),
            NetworkPolicy::Constrained {
                kind: NetworkConstraintKind::LowData,
                ..
            }
        ));
        assert!(matches!(
            classify_macos_path(false, true),
            NetworkPolicy::Constrained {
                kind: NetworkConstraintKind::Metered,
                ..
            }
        ));
    }

    #[test]
    fn linux_network_manager_metered_classification_covers_all_enum_values() {
        assert_eq!(classify_linux_nm_metered(0), NetworkPolicy::Unrestricted);
        assert_eq!(classify_linux_nm_metered(2), NetworkPolicy::Unrestricted);
        assert_eq!(classify_linux_nm_metered(4), NetworkPolicy::Unrestricted);
        for metered in [1, 3] {
            assert!(matches!(
                classify_linux_nm_metered(metered),
                NetworkPolicy::Constrained {
                    kind: NetworkConstraintKind::Metered,
                    ..
                }
            ));
        }
    }

    #[tokio::test]
    async fn system_network_policy_probe_completes_cleanly_on_host_os() {
        let probe = SystemNetworkPolicyProbe::new();
        let _policy = probe.check().await;
    }
}
