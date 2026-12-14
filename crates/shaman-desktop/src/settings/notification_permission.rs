//! A local warning on the Notifications row. The OS can refuse delivery even when the selected events are enabled.

use std::sync::{Arc, OnceLock};

use rune_notify::Permission;
use shaman_protocol::{
    NotificationEvents, SettingMutation,
    settings::{SettingDescriptor, SettingGroup, keys::NOTIFICATIONS_EVENTS},
};

use crate::{platform::Platform, window::Window};

#[derive(Clone)]
pub(crate) struct NotificationPermission {
    pub(crate) wake: rune::Waker,
    check: Option<Arc<OnceLock<Permission>>>,
    /// The row and its tab keep their warning until a fresh answer arrives after a focus change.
    warning: Option<&'static SettingDescriptor>,
}

impl Default for NotificationPermission {
    fn default() -> Self {
        Self {
            wake: Arc::new(|| {}),
            check: None,
            warning: None,
        }
    }
}

impl NotificationPermission {
    pub(super) fn clear(&mut self) {
        self.check = None;
        self.warning = None;
    }

    pub(crate) fn refresh(&mut self) {
        self.check = None;
    }

    #[cfg(any(debug_assertions, test))]
    pub(crate) fn pose(&mut self, status: Permission) {
        self.check = Some(Arc::new(OnceLock::from(status)));
    }

    pub(super) fn warns_group(&self, group: SettingGroup) -> bool {
        self.warning.is_some_and(|row| row.group == group)
    }

    pub(super) fn warning_for(
        &self,
        row: &SettingDescriptor,
        platform: Platform,
    ) -> Option<&'static str> {
        if self.warning?.key != row.key {
            return None;
        }
        Some(match platform {
            Platform::Mac => {
                "macOS is blocking notifications. In System Settings → Notifications → Shaman, turn on Allow Notifications."
            }
            Platform::Windows => {
                "Windows is blocking notifications. Check Settings → System → Notifications for Shaman."
            }
            Platform::Linux => {
                "Your desktop is blocking notifications. Check Shaman’s notification permissions in your system settings."
            }
        })
    }
}

impl Window {
    /// Follow the displayed choice, including an edit the Server hasn't answered yet.
    fn enabled_notification_row(&self) -> Option<&'static SettingDescriptor> {
        let row = self
            .settings
            .schema()
            .iter()
            .find(|d| d.key == NOTIFICATIONS_EVENTS)?;
        matches!(
            self.settings.displayed_mutation(row, self.model.settings()),
            SettingMutation::NotificationsEvents {
                value: Some(NotificationEvents::All | NotificationEvents::Attention)
            }
        )
        .then_some(row)
    }

    /// Read once on opening, enabling or returning from system settings. Only a definite denial warrants a warning.
    pub(crate) fn poll_notification_permission(&mut self) -> bool {
        if !self.settings.is_open() {
            return false;
        }
        let row = self.enabled_notification_row();
        let permission = &mut self.settings.notification_permission;
        let was_blocked = permission.warning.is_some();
        if let Some(row) = row {
            let check = permission.check.get_or_insert_with(|| {
                self.services
                    .notifications
                    .permission(permission.wake.clone())
            });
            if let Some(status) = check.get() {
                permission.warning = (*status == Permission::Denied).then_some(row);
            }
        } else {
            permission.clear();
        }
        was_blocked != permission.warning.is_some()
    }
}
