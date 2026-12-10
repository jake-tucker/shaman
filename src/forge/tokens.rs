//! The personal access tokens saved for Forge Hosts in a Server's Settings
//! (ADR-0109): each kept in a [`FallbackSecretStore`] — the platform
//! credential store where it answers, a private file where it does not — and
//! named, with nothing secret, in `forge-tokens.json` under the data
//! directory. No token is ever written to a Config Document.

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard},
    time::Duration,
};

use anyhow::{Context, anyhow};
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use super::ForgeHost;
use crate::{
    protocol::{ForgeStorageTier, token_hint},
    secret_store::{
        ItemId, SecretNamespace,
        fallback::{FallbackSecretStore, SecretStorageTier},
    },
};

/// The file naming each saved token's item, under the data directory.
const RECORDS: &str = "forge-tokens.json";

/// What is recorded of a saved token: where it is kept, and enough to
/// recognise it by, never the token.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub(crate) struct TokenRecord {
    pub(crate) item: ItemId,
    pub(crate) hint: String,
    pub(crate) tier: StoredTier,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) login: Option<String>,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum StoredTier {
    Keychain,
    PrivateFile,
}

impl From<SecretStorageTier> for StoredTier {
    fn from(tier: SecretStorageTier) -> Self {
        match tier {
            SecretStorageTier::Keychain => Self::Keychain,
            SecretStorageTier::PrivateFile => Self::PrivateFile,
        }
    }
}

impl From<StoredTier> for ForgeStorageTier {
    fn from(tier: StoredTier) -> Self {
        match tier {
            StoredTier::Keychain => Self::Keychain,
            StoredTier::PrivateFile => Self::PrivateFile,
        }
    }
}

#[derive(Default, Deserialize, Serialize)]
struct Records {
    #[serde(default)]
    hosts: BTreeMap<String, TokenRecord>,
}

/// A saved token, read back.
#[derive(Clone)]
pub(crate) struct SavedToken {
    pub(crate) token: Zeroizing<String>,
}

/// The tokens saved for a Server's Forge Hosts.
pub(crate) struct SavedTokens {
    records_file: PathBuf,
    store: Arc<FallbackSecretStore>,
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    records: Option<Records>,
    /// The tokens read back so far, so the credential store is asked once.
    read: BTreeMap<String, Zeroizing<String>>,
}

impl SavedTokens {
    pub(crate) fn new(data_dir: &Path, timeout: Duration) -> Self {
        Self {
            records_file: data_dir.join(RECORDS),
            store: Arc::new(FallbackSecretStore::for_this_build(
                SecretNamespace::GithubToken,
                data_dir,
                timeout,
            )),
            state: Mutex::default(),
        }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn with_records<T>(&self, read: impl FnOnce(&mut Records) -> T) -> T {
        let mut state = self.lock();
        let records = state.records.get_or_insert_with(|| {
            std::fs::read(&self.records_file)
                .ok()
                .and_then(|bytes| serde_json::from_slice(&bytes).ok())
                .unwrap_or_default()
        });
        read(records)
    }

    fn write_records(&self, records: &Records) -> anyhow::Result<()> {
        let bytes = serde_json::to_vec_pretty(records)?;
        if let Some(parent) = self.records_file.parent() {
            std::fs::create_dir_all(parent)?;
        }
        crate::runtime::replace_private_file(&self.records_file, &bytes)
            .with_context(|| format!("could not write {:?}", self.records_file))
    }

    /// What is recorded of the token saved for `host`, where one is.
    pub(crate) fn record(&self, host: &ForgeHost) -> Option<TokenRecord> {
        self.with_records(|records| records.hosts.get(host.as_str()).cloned())
    }

    /// The hosts a token is saved for.
    pub(crate) fn hosts(&self) -> Vec<ForgeHost> {
        self.with_records(|records| {
            records
                .hosts
                .keys()
                .filter_map(|host| ForgeHost::parse(host))
                .collect()
        })
    }

    /// The token saved for `host`, where one is.
    pub(crate) async fn get(&self, host: &ForgeHost) -> anyhow::Result<Option<SavedToken>> {
        if let Some(token) = self.lock().read.get(host.as_str()) {
            return Ok(Some(SavedToken {
                token: token.clone(),
            }));
        }
        let Some(record) = self.record(host) else {
            return Ok(None);
        };
        let store = Arc::clone(&self.store);
        let item = record.item;
        let kept = tokio::task::spawn_blocking(move || store.get(&item))
            .await
            .map_err(|error| anyhow!("{error}"))?
            .map_err(|unavailable| anyhow!("{unavailable}"))?;
        let Some(kept) = kept else {
            return Ok(None);
        };
        // Where it is kept is what the store says, should a put that failed
        // midway have left it elsewhere than recorded.
        let tier = StoredTier::from(kept.tier);
        if tier != record.tier {
            self.with_records(|records| {
                if let Some(held) = records.hosts.get_mut(host.as_str()) {
                    held.tier = tier;
                }
            });
        }
        let token = Zeroizing::new(String::from_utf8_lossy(&kept.bytes).into_owned());
        self.lock()
            .read
            .insert(host.as_str().to_owned(), token.clone());
        Ok(Some(SavedToken { token }))
    }

    /// Saves `token` for `host`, as `login`'s, in place of any saved before:
    /// a new item each time, the one it replaces deleted once the new one is
    /// recorded.
    pub(crate) async fn save(
        &self,
        host: &ForgeHost,
        token: Zeroizing<String>,
        login: Option<String>,
    ) -> anyhow::Result<StoredTier> {
        let item = ItemId::random();
        let store = Arc::clone(&self.store);
        let label = format!("Shaman: GitHub token for {host}");
        let bytes = token.clone();
        let tier = tokio::task::spawn_blocking(move || store.put(&item, &label, bytes.as_bytes()))
            .await
            .map_err(|error| anyhow!("{error}"))?
            .map_err(|unavailable| anyhow!("{unavailable}"))?;
        let record = TokenRecord {
            item,
            hint: token_hint(&token),
            tier: tier.into(),
            login,
        };
        let replaced = self.with_records(|records| -> anyhow::Result<Option<TokenRecord>> {
            let replaced = records
                .hosts
                .insert(host.as_str().to_owned(), record.clone());
            self.write_records(records)?;
            Ok(replaced)
        })?;
        self.lock().read.insert(host.as_str().to_owned(), token);
        if let Some(replaced) = replaced {
            self.delete_item(replaced.item).await;
        }
        Ok(record.tier)
    }

    /// Forgets the token saved for `host`, where one is.
    pub(crate) async fn remove(&self, host: &ForgeHost) -> anyhow::Result<()> {
        let removed = self.with_records(|records| -> anyhow::Result<Option<TokenRecord>> {
            let removed = records.hosts.remove(host.as_str());
            if removed.is_some() {
                self.write_records(records)?;
            }
            Ok(removed)
        })?;
        self.lock().read.remove(host.as_str());
        if let Some(removed) = removed {
            self.delete_item(removed.item).await;
        }
        Ok(())
    }

    async fn delete_item(&self, item: ItemId) {
        let store = Arc::clone(&self.store);
        let deleted = tokio::task::spawn_blocking(move || store.delete(&item)).await;
        if let Ok(Err(unavailable)) = deleted {
            tracing::warn!(
                "a replaced GitHub token's item {item} could not be deleted: {unavailable}"
            );
        }
    }
}
