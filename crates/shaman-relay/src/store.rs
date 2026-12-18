//! The Relay's records: its Accounts, the identities that log in as them,
//! and the Logins that stand under them, kept in SQLite. A Login stands while
//! its Account has not lapsed, and — where the Relay requires a fresh login
//! every so often — while the Account has been logged in as since.
//!
//! These are held to ADR-0047: a Relay upgraded in place keeps them, so the
//! schema moves forward by migration and is never replaced.
//!
//! The operator's command line keeps them too, from a process of its own
//! while the Relay may be running on them, so each step that reads and then
//! writes them takes SQLite's write lock as it begins, waiting its turn
//! rather than failing on what the other process wrote meanwhile.

use std::{
    collections::{HashMap, HashSet},
    num::NonZeroU32,
    path::Path,
    sync::{Arc, Mutex},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result};
use diesel::{
    OptionalExtension, SqliteConnection,
    connection::SimpleConnection,
    migration::{Migration as _, MigrationSource},
    prelude::*,
    sqlite::Sqlite,
    upsert::excluded,
};
use diesel_migrations::{EmbeddedMigrations, MigrationHarness, embed_migrations};

use crate::identity::Identity;

const MIGRATIONS: EmbeddedMigrations = embed_migrations!("migrations");

/// The longest one step of the store waits on SQLite's own locks — another
/// process holding the database, such as the operator's command line —
/// before it fails rather than waiting on.
const BUSY_TIMEOUT_MS: u32 = 5000;

/// How many removals one question about them names, well within the most
/// values SQLite takes in one statement.
const REMOVALS_ASKED_AFTER_AT_ONCE: usize = 500;

diesel::table! {
    accounts (id) {
        id -> BigInt,
        created_at -> BigInt,
        logged_in_at -> BigInt,
        lapsed_at -> Nullable<BigInt>,
    }
}

diesel::table! {
    identities (provider, subject) {
        provider -> Text,
        subject -> Text,
        username -> Text,
        account_id -> BigInt,
    }
}

diesel::table! {
    logins (server_key) {
        server_key -> Binary,
        fingerprint -> Text,
        account_id -> BigInt,
        hostname -> Text,
        formed_at -> BigInt,
    }
}

diesel::table! {
    named_users (provider, name) {
        provider -> Text,
        name -> Text,
        subject -> Text,
        named_at -> BigInt,
    }
}

diesel::table! {
    named_organizations (provider, name) {
        provider -> Text,
        name -> Text,
        organization -> Text,
        named_at -> BigInt,
    }
}

diesel::table! {
    removed_logins (id) {
        id -> BigInt,
        server_key -> Binary,
        removed_at -> BigInt,
    }
}

diesel::joinable!(identities -> accounts (account_id));
diesel::joinable!(logins -> accounts (account_id));
diesel::allow_tables_to_appear_in_same_query!(accounts, identities, logins);

/// An Account as the Relay keeps it, with the one identity that logs in as
/// it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Account {
    pub id: i64,
    /// The identity provider the Account's identity is at.
    pub provider: String,
    /// The provider's stable id for that identity, by which it is known.
    pub subject: String,
    /// The name the identity had at its latest login: a label, never a key.
    pub username: String,
    /// Whether the Account has lapsed: every Login under it refused until one
    /// of its Servers logs in afresh.
    pub lapsed: bool,
}

/// A Login as the Relay keeps it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Login {
    /// The Account the Login stands under.
    pub account: i64,
    /// The fingerprint of the identity key the Login is tied to.
    pub fingerprint: String,
    /// The hostname the Server reported as it logged in.
    pub hostname: String,
    /// When the Login was formed.
    pub formed_at: SystemTime,
}

/// An Account a Login stands under, to be checked against the Relay's
/// admission rules, with the identity that logs in as it.
pub(crate) struct StandingAccount {
    pub(crate) id: i64,
    pub(crate) provider: String,
    pub(crate) identity: Identity,
    /// When it was last logged in as, in seconds since the Unix epoch.
    pub(crate) logged_in_at: i64,
}

impl StandingAccount {
    /// Whether it has not been logged in as since `fresh_since`, so that a
    /// Relay requiring a fresh login since then lapses it.
    pub(crate) fn is_due(&self, fresh_since: Option<SystemTime>) -> bool {
        self.logged_in_at <= since(fresh_since)
    }
}

/// Account login time from the same snapshot as both parties.
pub(crate) struct LoginTime(i64);

impl LoginTime {
    pub(crate) fn is_due(&self, fresh_since: Option<SystemTime>) -> bool {
        self.0 <= since(fresh_since)
    }
}

/// A login recorded: the Account it stands under, as the Server is told of
/// it, and by its id, and the Account the key's Login stood under before, by
/// its id, where the key held one.
pub(crate) struct Recorded {
    pub(crate) account: shaman_relay_protocol::Account,
    pub(crate) id: i64,
    pub(crate) previous: Option<i64>,
    /// Whether the operator had removed a Login the key held, and the Relay
    /// had yet to cut what stood on it.
    pub(crate) removed: bool,
}

impl Recorded {
    /// Whether what stood on the key's Login before stands on another Login
    /// than the one recorded: the Login having moved to another Account than
    /// the one it stood under, or been removed by the operator before the
    /// Relay had cut what stood on it.
    pub(crate) fn moved(&self) -> bool {
        self.removed || self.previous.is_some_and(|previous| previous != self.id)
    }
}

/// The two Logins a join is made between, and the Account both stand under.
pub(crate) struct Parties {
    pub(crate) account: Account,
    /// The Login of the Server that asked for the join.
    pub(crate) joining: Login,
    /// The Login of the Server the join was asked of.
    pub(crate) serving: Login,
}

/// Summary of legacy pre-`unstable-2` login and removal records purged on
/// startup (ADR-0117, Spec #1130).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct LegacyPurgeReport {
    /// Legacy pre-`unstable-2` rows removed from `logins`.
    pub logins_removed: usize,
    /// Legacy pre-`unstable-2` rows removed from `removed_logins`.
    pub removal_records_removed: usize,
}

/// The Relay's SQLite records.
#[derive(Clone)]
pub struct Store {
    connection: Arc<Mutex<SqliteConnection>>,
}

impl Store {
    /// Opens the records at `path`, creating them where there are none and
    /// carrying older ones forward — refusing those a newer Relay has carried
    /// further forward than this one knows how to read.
    pub fn open(path: &Path) -> Result<Self> {
        let mut connection = connect(path)?;
        connection
            .run_pending_migrations(MIGRATIONS)
            .map_err(|error| anyhow::anyhow!("migrate the Relay's database: {error}"))?;
        Ok(Self::over(connection))
    }

    /// Opens the records at `path` as they are, refusing them unless this
    /// Relay keeps them as they were last carried forward: never carrying
    /// them forward itself, so nothing reading them — an older Relay running
    /// on them, say — finds them changed under it. Only a Relay that runs
    /// carries them forward.
    pub(crate) fn open_as_they_are(path: &Path) -> Result<Self> {
        let mut connection = connect(path)?;
        let pending = connection.pending_migrations(MIGRATIONS).map_err(|error| {
            anyhow::anyhow!("read how far the Relay's database has been carried: {error}")
        })?;
        if let Some(next) = pending.first() {
            anyhow::bail!(
                "the Relay's database {path:?} was left by an older Relay than this command line, \
                 which does not carry it forward ({} is yet to be made): run this Relay on it \
                 with `shaman-relay run`, which carries it forward, before using this command line \
                 on it, or use the command line of the Relay that runs on it now",
                next.name()
            );
        }
        Ok(Self::over(connection))
    }

    fn over(connection: SqliteConnection) -> Self {
        Self {
            connection: Arc::new(Mutex::new(connection)),
        }
    }

    /// The Account the Login tied to `server_key` stands under — by its id,
    /// and as the Server is told of it, by its provider and username — where
    /// there is such a Login and it stands, fresh enough where a login is
    /// required since `fresh_since`.
    #[cfg(test)]
    pub(crate) async fn standing(
        &self,
        server_key: &[u8],
        fresh_since: Option<SystemTime>,
    ) -> Result<Option<(i64, shaman_relay_protocol::Account)>> {
        let server_key = server_key.to_vec();
        self.run(move |connection| {
            logins::table
                .inner_join(accounts::table)
                .inner_join(identities::table.on(identities::account_id.eq(logins::account_id)))
                .filter(logins::server_key.eq(server_key))
                .filter(stands(since(fresh_since)))
                .select((
                    logins::account_id,
                    identities::provider,
                    identities::username,
                ))
                .first::<(i64, String, String)>(connection)
                .optional()
                .map(|found| {
                    found.map(|(account, provider, username)| {
                        (
                            account,
                            shaman_relay_protocol::Account { provider, username },
                        )
                    })
                })
                .context("read a Server's Login")
        })
        .await
    }

    /// The Account the Login tied to `server_key` stands under, by its id,
    /// where there is such a Login and it stands, fresh enough where a login
    /// is required since `fresh_since`.
    #[cfg(test)]
    pub(crate) async fn account_of(
        &self,
        server_key: &[u8],
        fresh_since: Option<SystemTime>,
    ) -> Result<Option<i64>> {
        let server_key = server_key.to_vec();
        self.run(move |connection| {
            logins::table
                .inner_join(accounts::table)
                .filter(logins::server_key.eq(server_key))
                .filter(stands(since(fresh_since)))
                .select(logins::account_id)
                .first::<i64>(connection)
                .optional()
                .context("read a Server's Account")
        })
        .await
    }

    /// The Logins under the Account whose id is `account`, by the identity key
    /// each is tied to and the hostname it reported, all but the one tied to
    /// `except`: the latest formed first, then by fingerprint, so one Login
    /// is always listed in one place among them, and no more than `at_most`
    /// of them, however many there are.
    #[cfg(test)]
    pub(crate) async fn logins_under(
        &self,
        account: i64,
        except: &[u8],
        at_most: usize,
    ) -> Result<Vec<(Vec<u8>, String)>> {
        let except = except.to_vec();
        self.run(move |connection| {
            logins::table
                .filter(logins::account_id.eq(account))
                .filter(logins::server_key.ne(except))
                .order((logins::formed_at.desc(), logins::fingerprint))
                .limit(i64::try_from(at_most).unwrap_or(i64::MAX))
                .select((logins::server_key, logins::hostname))
                .load::<(Vec<u8>, String)>(connection)
                .context("read the Logins under an Account")
        })
        .await
    }

    /// The Logins tied to `joining` and to `serving`, with the Account
    /// whose id is `account`, where both stand under it — fresh enough
    /// where a login is required since `fresh_since`.
    #[cfg(test)]
    pub(crate) async fn parties(
        &self,
        joining: &[u8],
        serving: &[u8],
        account: i64,
        fresh_since: Option<SystemTime>,
    ) -> Result<Option<Parties>> {
        let (joining, serving) = (joining.to_vec(), serving.to_vec());
        self.run(move |connection| {
            connection
                .transaction(|connection| {
                    let account_stands = accounts::table
                        .find(account)
                        .filter(stands(since(fresh_since)))
                        .count()
                        .get_result::<i64>(connection)?
                        > 0;
                    if !account_stands {
                        return Ok(None);
                    }
                    let standing = |connection: &mut SqliteConnection, key: Vec<u8>| {
                        logins::table
                            .find(key)
                            .filter(logins::account_id.eq(account))
                            .select(LOGIN_COLUMNS)
                            .first::<LoginRow>(connection)
                            .optional()
                            .map(|row| row.map(login))
                    };
                    let (Some(joining), Some(serving)) = (
                        standing(connection, joining)?,
                        standing(connection, serving)?,
                    ) else {
                        return Ok(None);
                    };
                    let identity = identities::table
                        .filter(identities::account_id.eq(account))
                        .order((identities::provider, identities::subject))
                        .select((
                            identities::provider,
                            identities::subject,
                            identities::username,
                        ))
                        .first::<(String, String, String)>(connection)
                        .optional()?;
                    diesel::QueryResult::Ok(identity.map(|(provider, subject, username)| Parties {
                        account: Account {
                            id: account,
                            provider,
                            subject,
                            username,
                            lapsed: false,
                        },
                        joining,
                        serving,
                    }))
                })
                .context("read the Logins a join is made between")
        })
        .await
    }

    /// The Account the identity `subject`, at `provider`, answers to, by its
    /// id, where it answers to one.
    pub(crate) async fn account_answering(
        &self,
        provider: &str,
        subject: &str,
    ) -> Result<Option<i64>> {
        let (provider, subject) = (provider.to_owned(), subject.to_owned());
        self.run(move |connection| {
            identities::table
                .find((provider, subject))
                .select(identities::account_id)
                .first::<i64>(connection)
                .optional()
                .context("read the Account an identity answers to")
        })
        .await
    }

    /// Records that `identity`, at `provider`, logged in for the Server whose
    /// key is `server_key`: finds the Account that identity answers to, or
    /// creates one, and ties a Login under it to the key, labelled with
    /// `hostname`. A Login the key already held is formed anew under it. The
    /// Account is logged in as afresh, which restores it where it had lapsed,
    /// and every Login under it with it.
    ///
    /// Records nothing at all, answering `None`, where the key holds no Login
    /// under the Account and the Account already holds `logins_per_account`
    /// Logins: a key logging in again holds the place it has, whatever the
    /// cap has come to since, and one moving from another Account takes a
    /// place it does not. A lapsed Account's Logins hold their places, so
    /// only a Server holding one of them restores it at its cap.
    /// Test-only helper to insert raw-key rows when exercising store invariants
    /// and legacy `unstable-1` purge behavior. Production code uses
    /// [`Store::record_login_v2`] exclusively.
    #[cfg(test)]
    pub(crate) async fn record_login(
        &self,
        provider: &str,
        identity: Identity,
        server_key: &[u8],
        hostname: String,
        now: SystemTime,
        logins_per_account: NonZeroU32,
    ) -> Result<Option<Recorded>> {
        let provider = provider.to_owned();
        let server_key = server_key.to_vec();
        let now = unix_seconds(now);
        self.run(move |connection| {
            connection
                .immediate_transaction(|connection| {
                    let previous = logins::table
                        .find(&server_key)
                        .select(logins::account_id)
                        .first::<i64>(connection)
                        .optional()?;
                    let known = identities::table
                        .find((&provider, &identity.subject))
                        .select(identities::account_id)
                        .first::<i64>(connection)
                        .optional()?;
                    // A key renewing the Login it holds under the Account
                    // takes no place it does not hold already, however far
                    // the cap has been lowered since that Login was formed.
                    if let Some(account) = known.filter(|account| previous != Some(*account)) {
                        let others = logins::table
                            .filter(logins::account_id.eq(account))
                            .filter(logins::server_key.ne(&server_key))
                            .count()
                            .get_result::<i64>(connection)?;
                        if others >= i64::from(logins_per_account.get()) {
                            return Ok(None);
                        }
                    }
                    let account = match known {
                        Some(account) => {
                            diesel::update(accounts::table.find(account))
                                .set((
                                    accounts::logged_in_at.eq(now),
                                    accounts::lapsed_at.eq(None::<i64>),
                                ))
                                .execute(connection)?;
                            account
                        }
                        None => diesel::insert_into(accounts::table)
                            .values((accounts::created_at.eq(now), accounts::logged_in_at.eq(now)))
                            .returning(accounts::id)
                            .get_result::<i64>(connection)?,
                    };
                    diesel::insert_into(identities::table)
                        .values((
                            identities::provider.eq(&provider),
                            identities::subject.eq(&identity.subject),
                            identities::username.eq(&identity.username),
                            identities::account_id.eq(account),
                        ))
                        .on_conflict((identities::provider, identities::subject))
                        .do_update()
                        .set(identities::username.eq(excluded(identities::username)))
                        .execute(connection)?;
                    // A Login formed — and only one formed — forgets that a
                    // Login the key held was removed, its caller cutting
                    // what stood on that one instead of the Relay's next look
                    // for removals.
                    let removed = diesel::delete(
                        removed_logins::table.filter(removed_logins::server_key.eq(&server_key)),
                    )
                    .execute(connection)?
                        > 0;
                    diesel::insert_into(logins::table)
                        .values((
                            logins::server_key.eq(&server_key),
                            logins::fingerprint.eq(legacy_unstable1_fingerprint(&server_key)),
                            logins::account_id.eq(account),
                            logins::hostname.eq(&hostname),
                            logins::formed_at.eq(now),
                        ))
                        .on_conflict(logins::server_key)
                        .do_update()
                        .set((
                            logins::account_id.eq(excluded(logins::account_id)),
                            logins::hostname.eq(excluded(logins::hostname)),
                            logins::formed_at.eq(excluded(logins::formed_at)),
                        ))
                        .execute(connection)?;
                    diesel::QueryResult::Ok(Some((account, previous, removed)))
                })
                .context("record a Login")
                .map(|recorded| {
                    recorded.map(|(id, previous, removed)| Recorded {
                        account: shaman_relay_protocol::Account {
                            provider,
                            username: identity.username,
                        },
                        id,
                        previous,
                        removed,
                    })
                })
        })
        .await
    }

    /// Every Account a Login stands under, with the identity that logs in as
    /// it, in the order they were made.
    pub(crate) async fn standing_accounts(&self) -> Result<Vec<StandingAccount>> {
        self.run(|connection| {
            let rows = accounts::table
                .inner_join(identities::table)
                .filter(accounts::lapsed_at.is_null())
                .filter(diesel::dsl::exists(
                    logins::table.filter(logins::account_id.eq(accounts::id)),
                ))
                .order((accounts::id, identities::provider, identities::subject))
                .select((
                    accounts::id,
                    identities::provider,
                    identities::subject,
                    identities::username,
                    accounts::logged_in_at,
                ))
                .load::<(i64, String, String, String, i64)>(connection)
                .context("list the Accounts Logins stand under")?;
            let mut standing = Vec::<StandingAccount>::with_capacity(rows.len());
            for (id, provider, subject, username, logged_in_at) in rows {
                // An Account is checked once, by the first identity that
                // logs in as it.
                if standing.last().is_none_or(|last| last.id != id) {
                    standing.push(StandingAccount {
                        id,
                        provider,
                        identity: Identity { subject, username },
                        logged_in_at,
                    });
                }
            }
            Ok(standing)
        })
        .await
    }

    /// Lapses the Account `account`, where it stands — and, where
    /// `unless_logged_in_since` is given, where it has not been logged in as
    /// since then: answers the identity keys of the Logins under it, which
    /// stand no longer, or `None` where it did not lapse. Nothing of it is
    /// forgotten.
    pub(crate) async fn lapse(
        &self,
        account: i64,
        now: SystemTime,
        unless_logged_in_since: Option<i64>,
    ) -> Result<Option<Vec<Vec<u8>>>> {
        let now = unix_seconds(now);
        self.run(move |connection| {
            connection
                .immediate_transaction(|connection| {
                    let standing = accounts::table
                        .find(account)
                        .filter(accounts::lapsed_at.is_null())
                        .filter(
                            accounts::logged_in_at.le(unless_logged_in_since.unwrap_or(i64::MAX)),
                        );
                    let lapsed = diesel::update(standing)
                        .set(accounts::lapsed_at.eq(now))
                        .execute(connection)?;
                    if lapsed == 0 {
                        return Ok(None);
                    }
                    logins::table
                        .filter(logins::account_id.eq(account))
                        .select(logins::server_key)
                        .load::<Vec<u8>>(connection)
                        .map(Some)
                })
                .context("lapse an Account")
        })
        .await
    }

    /// Forgets the Login tied to `server_key`, answering whether there was
    /// one.
    #[cfg(test)]
    pub(crate) async fn forget(&self, server_key: &[u8]) -> Result<bool> {
        let server_key = server_key.to_vec();
        self.run(move |connection| {
            diesel::delete(logins::table.find(server_key))
                .execute(connection)
                .map(|removed| removed > 0)
                .context("forget a Login")
        })
        .await
    }

    /// The Account the Login tied to full fingerprint
    /// `fingerprint` stands under — by its id, and as the Server is told of it
    /// — where there is such a Login and it stands.
    pub(crate) async fn standing_by_fingerprint(
        &self,
        fingerprint: &shaman_relay_protocol::v2::Fingerprint,
        fresh_since: Option<SystemTime>,
    ) -> Result<Option<(i64, shaman_relay_protocol::Account)>> {
        let fp = fingerprint.to_hex();
        self.run(move |connection| {
            logins::table
                .inner_join(accounts::table)
                .inner_join(identities::table.on(identities::account_id.eq(logins::account_id)))
                .filter(logins::fingerprint.eq(fp))
                .filter(stands(since(fresh_since)))
                .select((
                    logins::account_id,
                    identities::provider,
                    identities::username,
                ))
                .first::<(i64, String, String)>(connection)
                .optional()
                .map(|found| {
                    found.map(|(account, provider, username)| {
                        (
                            account,
                            shaman_relay_protocol::Account { provider, username },
                        )
                    })
                })
                .context("read a Server's Login by fingerprint")
        })
        .await
    }

    /// The Account the Login tied to full fingerprint
    /// `fingerprint` stands under, by its id.
    pub(crate) async fn account_of_fingerprint(
        &self,
        fingerprint: &shaman_relay_protocol::v2::Fingerprint,
        fresh_since: Option<SystemTime>,
    ) -> Result<Option<i64>> {
        let fp = fingerprint.to_hex();
        self.run(move |connection| {
            logins::table
                .inner_join(accounts::table)
                .filter(logins::fingerprint.eq(fp))
                .filter(stands(since(fresh_since)))
                .select(logins::account_id)
                .first::<i64>(connection)
                .optional()
                .context("read a Server's Account by fingerprint")
        })
        .await
    }

    /// The Logins under `account`, by full fingerprint and
    /// hostname, all except `except`: latest formed first, then by fingerprint.
    pub(crate) async fn logins_under_fingerprints(
        &self,
        account: i64,
        except: &shaman_relay_protocol::v2::Fingerprint,
        at_most: usize,
    ) -> Result<Vec<(shaman_relay_protocol::v2::Fingerprint, String)>> {
        let except = except.to_hex();
        self.run(move |connection| {
            let rows = logins::table
                .filter(logins::account_id.eq(account))
                .filter(logins::fingerprint.ne(except))
                .order((logins::formed_at.desc(), logins::fingerprint))
                .limit(i64::try_from(at_most).unwrap_or(i64::MAX))
                .select((logins::fingerprint, logins::hostname))
                .load::<(String, String)>(connection)
                .context("read the Logins under an Account by fingerprint")?;
            Ok(rows
                .into_iter()
                .filter_map(|(fp, hostname)| {
                    shaman_relay_protocol::v2::Fingerprint::from_hex(&fp)
                        .ok()
                        .map(|fp| (fp, hostname))
                })
                .collect())
        })
        .await
    }

    /// The Logins tied to full fingerprints `joining` and
    /// `serving`, with Account `account`, where both stand under it.
    pub(crate) async fn parties_by_fingerprint(
        &self,
        joining: &shaman_relay_protocol::v2::Fingerprint,
        serving: &shaman_relay_protocol::v2::Fingerprint,
        account: i64,
        fresh_since: Option<SystemTime>,
    ) -> Result<Option<Parties>> {
        Ok(self
            .standing_pair(joining, serving, account, fresh_since)
            .await?
            .map(|(parties, _)| parties))
    }

    pub(crate) async fn standing_pair(
        &self,
        joining: &shaman_relay_protocol::v2::Fingerprint,
        serving: &shaman_relay_protocol::v2::Fingerprint,
        account: i64,
        fresh_since: Option<SystemTime>,
    ) -> Result<Option<(Parties, LoginTime)>> {
        let (joining, serving) = (joining.to_hex(), serving.to_hex());
        self.run(move |connection| {
            connection
                .transaction(|connection| {
                    let Some(logged_in_at) = accounts::table
                        .find(account)
                        .filter(stands(since(fresh_since)))
                        .select(accounts::logged_in_at)
                        .first::<i64>(connection)
                        .optional()?
                    else {
                        return Ok(None);
                    };
                    let standing = |connection: &mut SqliteConnection, fp: String| {
                        logins::table
                            .filter(logins::fingerprint.eq(fp))
                            .filter(logins::account_id.eq(account))
                            .select(LOGIN_COLUMNS)
                            .first::<LoginRow>(connection)
                            .optional()
                            .map(|row| row.map(login))
                    };
                    let (Some(joining), Some(serving)) = (
                        standing(connection, joining)?,
                        standing(connection, serving)?,
                    ) else {
                        return Ok(None);
                    };
                    let identity = identities::table
                        .filter(identities::account_id.eq(account))
                        .order((identities::provider, identities::subject))
                        .select((
                            identities::provider,
                            identities::subject,
                            identities::username,
                        ))
                        .first::<(String, String, String)>(connection)
                        .optional()?;
                    diesel::QueryResult::Ok(
                        identity
                            .map(|(provider, subject, username)| Parties {
                                account: Account {
                                    id: account,
                                    provider,
                                    subject,
                                    username,
                                    lapsed: false,
                                },
                                joining,
                                serving,
                            })
                            .map(|parties| (parties, LoginTime(logged_in_at))),
                    )
                })
                .context("read the Logins a join is made between by fingerprint")
        })
        .await
    }

    /// Records a Login for `canonical_identity`, storing its
    /// canonical bytes in `server_key` and its full 64-hex BLAKE3-256 pin in
    /// `fingerprint`.
    pub(crate) async fn record_login_v2(
        &self,
        provider: &str,
        identity: Identity,
        canonical_identity: &shaman_relay_protocol::v2::CanonicalIdentity,
        hostname: String,
        now: SystemTime,
        logins_per_account: NonZeroU32,
    ) -> Result<Option<Recorded>> {
        let provider = provider.to_owned();
        let server_key = canonical_identity.as_bytes().to_vec();
        let fingerprint = canonical_identity.fingerprint().to_hex();
        let now = unix_seconds(now);
        self.run(move |connection| {
            connection
                .immediate_transaction(|connection| {
                    let previous = logins::table
                        .filter(logins::fingerprint.eq(&fingerprint))
                        .select(logins::account_id)
                        .first::<i64>(connection)
                        .optional()?;
                    let known = identities::table
                        .find((&provider, &identity.subject))
                        .select(identities::account_id)
                        .first::<i64>(connection)
                        .optional()?;
                    if let Some(account) = known.filter(|account| previous != Some(*account)) {
                        let others = logins::table
                            .filter(logins::account_id.eq(account))
                            .filter(logins::fingerprint.ne(&fingerprint))
                            .count()
                            .get_result::<i64>(connection)?;
                        if others >= i64::from(logins_per_account.get()) {
                            return Ok(None);
                        }
                    }
                    let account = match known {
                        Some(account) => {
                            diesel::update(accounts::table.find(account))
                                .set((
                                    accounts::logged_in_at.eq(now),
                                    accounts::lapsed_at.eq(None::<i64>),
                                ))
                                .execute(connection)?;
                            account
                        }
                        None => diesel::insert_into(accounts::table)
                            .values((accounts::created_at.eq(now), accounts::logged_in_at.eq(now)))
                            .returning(accounts::id)
                            .get_result::<i64>(connection)?,
                    };
                    diesel::insert_into(identities::table)
                        .values((
                            identities::provider.eq(&provider),
                            identities::subject.eq(&identity.subject),
                            identities::username.eq(&identity.username),
                            identities::account_id.eq(account),
                        ))
                        .on_conflict((identities::provider, identities::subject))
                        .do_update()
                        .set(identities::username.eq(excluded(identities::username)))
                        .execute(connection)?;
                    let removed = diesel::delete(
                        removed_logins::table.filter(removed_logins::server_key.eq(&server_key)),
                    )
                    .execute(connection)?
                        > 0;
                    diesel::insert_into(logins::table)
                        .values((
                            logins::server_key.eq(&server_key),
                            logins::fingerprint.eq(&fingerprint),
                            logins::account_id.eq(account),
                            logins::hostname.eq(&hostname),
                            logins::formed_at.eq(now),
                        ))
                        .on_conflict(logins::server_key)
                        .do_update()
                        .set((
                            logins::fingerprint.eq(excluded(logins::fingerprint)),
                            logins::account_id.eq(excluded(logins::account_id)),
                            logins::hostname.eq(excluded(logins::hostname)),
                            logins::formed_at.eq(excluded(logins::formed_at)),
                        ))
                        .execute(connection)?;
                    diesel::QueryResult::Ok(Some((account, previous, removed)))
                })
                .context("record a relay login")
                .map(|recorded| {
                    recorded.map(|(id, previous, removed)| Recorded {
                        account: shaman_relay_protocol::Account {
                            provider,
                            username: identity.username,
                        },
                        id,
                        previous,
                        removed,
                    })
                })
        })
        .await
    }

    /// Forgets the Login tied to full fingerprint `fingerprint`.
    pub(crate) async fn forget_by_fingerprint(
        &self,
        fingerprint: &shaman_relay_protocol::v2::Fingerprint,
    ) -> Result<bool> {
        let fp = fingerprint.to_hex();
        self.run(move |connection| {
            diesel::delete(logins::table.filter(logins::fingerprint.eq(fp)))
                .execute(connection)
                .map(|removed| removed > 0)
                .context("forget a Login by fingerprint")
        })
        .await
    }

    /// Idempotently removes positively identified legacy pre-`unstable-2`
    /// logins and removal records from the database — freeing account login
    /// capacity even for absent machines — while preserving accounts,
    /// identity-provider associations (`identities`), admission name pins
    /// (`named_users`, `named_organizations`), current `unstable-2` records,
    /// and any unknown-format, unknown-strategy, or damaged records (ADR-0117,
    /// Spec #1130).
    pub async fn purge_legacy_logins(&self) -> Result<LegacyPurgeReport> {
        self.run(|connection| {
            connection
                .immediate_transaction(|connection| {
                    let login_rows = logins::table
                        .select((logins::server_key, logins::fingerprint))
                        .load::<(Vec<u8>, String)>(connection)?;
                    let mut logins_removed = 0usize;
                    for (server_key, fingerprint) in login_rows {
                        let is_legacy = is_legacy_unstable1_spki(&server_key)
                            && legacy_unstable1_fingerprint(&server_key) == fingerprint;
                        if is_legacy {
                            logins_removed += diesel::delete(logins::table.find(&server_key))
                                .execute(connection)?;
                        }
                    }

                    let removed_rows = removed_logins::table
                        .select((removed_logins::id, removed_logins::server_key))
                        .load::<(i64, Vec<u8>)>(connection)?;
                    let mut removal_records_removed = 0usize;
                    for (id, server_key) in removed_rows {
                        let is_legacy = is_legacy_unstable1_spki(&server_key);
                        if is_legacy {
                            removal_records_removed +=
                                diesel::delete(removed_logins::table.find(id))
                                    .execute(connection)?;
                        }
                    }

                    diesel::QueryResult::Ok(LegacyPurgeReport {
                        logins_removed,
                        removal_records_removed,
                    })
                })
                .context("purge legacy pre-unstable-2 logins and removal records")
        })
        .await
    }

    /// The subject each of the users `names` names at `provider` was found
    /// to be when the Relay first started naming them, by name, where it has
    /// started naming them before. What was found for a name is kept however
    /// long the rules stop naming it, so named again it is the same identity.
    pub(crate) async fn named_users(
        &self,
        provider: &str,
        names: Vec<String>,
    ) -> Result<HashMap<String, String>> {
        let provider = provider.to_owned();
        self.run(move |connection| {
            named_users::table
                .filter(named_users::provider.eq(provider))
                .filter(named_users::name.eq_any(names))
                .select((named_users::name, named_users::subject))
                .load::<(String, String)>(connection)
                .map(|found| found.into_iter().collect())
                .context("read the users the admission rules name")
        })
        .await
    }

    /// The stable id of the organization each of the organizations `names`
    /// names at `provider` was found to be when the Relay first started
    /// naming it, by name, where it has started naming it before. What was
    /// found for a name is kept however long the rules stop naming it, so
    /// named again it is the same organization.
    pub(crate) async fn named_organizations(
        &self,
        provider: &str,
        names: Vec<String>,
    ) -> Result<HashMap<String, String>> {
        let provider = provider.to_owned();
        self.run(move |connection| {
            named_organizations::table
                .filter(named_organizations::provider.eq(provider))
                .filter(named_organizations::name.eq_any(names))
                .select((named_organizations::name, named_organizations::organization))
                .load::<(String, String)>(connection)
                .map(|found| found.into_iter().collect())
                .context("read the organizations the admission rules name")
        })
        .await
    }

    /// Keeps, from `now` on, each subject in `users` as who the user its name
    /// names at `provider` is, and each id in `organizations` as the
    /// organization its name names there: all of them, or none.
    pub(crate) async fn keep_names(
        &self,
        provider: &str,
        users: Vec<(String, String)>,
        organizations: Vec<(String, String)>,
        now: SystemTime,
    ) -> Result<()> {
        let provider = provider.to_owned();
        let now = unix_seconds(now);
        self.run(move |connection| {
            connection
                .immediate_transaction(|connection| {
                    for (name, subject) in &users {
                        diesel::insert_into(named_users::table)
                            .values((
                                named_users::provider.eq(&provider),
                                named_users::name.eq(name),
                                named_users::subject.eq(subject),
                                named_users::named_at.eq(now),
                            ))
                            .execute(connection)?;
                    }
                    for (name, organization) in &organizations {
                        diesel::insert_into(named_organizations::table)
                            .values((
                                named_organizations::provider.eq(&provider),
                                named_organizations::name.eq(name),
                                named_organizations::organization.eq(organization),
                                named_organizations::named_at.eq(now),
                            ))
                            .execute(connection)?;
                    }
                    diesel::QueryResult::Ok(())
                })
                .context("keep who and what the admission rules name")
        })
        .await
    }

    /// Every Account, in the order they were made.
    pub async fn accounts(&self) -> Result<Vec<Account>> {
        self.run(|connection| every_account(connection).context("list Accounts"))
            .await
    }

    /// Every Login, in the order they were formed.
    pub async fn logins(&self) -> Result<Vec<Login>> {
        self.run(|connection| every_login(connection).context("list Logins"))
            .await
    }

    /// Every Account, in the order they were made, and every Login, in the
    /// order they were formed, as they all stood at one moment.
    pub(crate) async fn listing(&self) -> Result<(Vec<Account>, Vec<Login>)> {
        self.run(|connection| {
            connection
                .transaction(|connection| {
                    diesel::QueryResult::Ok((every_account(connection)?, every_login(connection)?))
                })
                .context("list Accounts and Logins")
        })
        .await
    }

    /// Removes the Login whose identity key's fingerprint begins `prefix`,
    /// where just one does, noting at `now` that what stands on it is to be
    /// cut: answers every Login whose fingerprint begins so, with the Account
    /// it stands under — the one removed, or none, or those `prefix` cannot
    /// tell apart, none of which is removed — and the number the removal is
    /// noted by, where one was made. `prefix` is in lowercase hexadecimal, as
    /// fingerprints are.
    pub(crate) async fn remove_login(
        &self,
        prefix: &str,
        now: SystemTime,
    ) -> Result<(Vec<(Login, Account)>, Vec<i64>)> {
        let pattern = format!("{prefix}%");
        let now = unix_seconds(now);
        self.run(move |connection| {
            connection
                .immediate_transaction(|connection| {
                    let found = logins::table
                        .inner_join(accounts::table)
                        .inner_join(
                            identities::table.on(identities::account_id.eq(logins::account_id)),
                        )
                        .filter(logins::fingerprint.like(pattern))
                        .order((logins::formed_at, logins::fingerprint))
                        .select((
                            logins::server_key,
                            LOGIN_COLUMNS,
                            (
                                accounts::id,
                                identities::provider,
                                identities::subject,
                                identities::username,
                                accounts::lapsed_at,
                            ),
                        ))
                        .load::<(Vec<u8>, LoginRow, AccountRow)>(connection)?;
                    let noted = match found.as_slice() {
                        [(server_key, _, _)] => {
                            diesel::delete(logins::table.find(server_key)).execute(connection)?;
                            note_removed(connection, std::slice::from_ref(server_key), now)?
                        }
                        _ => Vec::new(),
                    };
                    diesel::QueryResult::Ok((
                        found
                            .into_iter()
                            .map(|(_, row, account_row)| (login(row), account(account_row)))
                            .collect(),
                        noted,
                    ))
                })
                .context("remove a Login")
        })
        .await
    }

    /// Removes the Account the identity `subject`, at `provider`, answers
    /// to, where it answers to one, with that identity and every Login under
    /// it, noting at `now` that what stands on each is to be cut: answers the
    /// Account and its Logins as they stood, and the numbers the removals of
    /// those Logins are noted by. Who and what the admission rules name is
    /// kept, so whoever they admit may log in again, as a new Account.
    pub(crate) async fn remove_account(
        &self,
        provider: &str,
        subject: &str,
        now: SystemTime,
    ) -> Result<Option<(Account, Vec<Login>, Vec<i64>)>> {
        let (provider, subject) = (provider.to_owned(), subject.to_owned());
        let now = unix_seconds(now);
        self.run(move |connection| {
            connection
                .immediate_transaction(|connection| {
                    let Some(row) = identities::table
                        .find((&provider, &subject))
                        .inner_join(accounts::table)
                        .select((
                            accounts::id,
                            identities::provider,
                            identities::subject,
                            identities::username,
                            accounts::lapsed_at,
                        ))
                        .first::<AccountRow>(connection)
                        .optional()?
                    else {
                        return Ok(None);
                    };
                    let removed = account(row);
                    let under_it = logins::table
                        .filter(logins::account_id.eq(removed.id))
                        .order((logins::formed_at, logins::fingerprint))
                        .select((logins::server_key, LOGIN_COLUMNS))
                        .load::<(Vec<u8>, LoginRow)>(connection)?;
                    let keys = under_it
                        .iter()
                        .map(|(server_key, _)| server_key.clone())
                        .collect::<Vec<_>>();
                    let noted = note_removed(connection, &keys, now)?;
                    diesel::delete(logins::table.filter(logins::account_id.eq(removed.id)))
                        .execute(connection)?;
                    diesel::delete(identities::table.filter(identities::account_id.eq(removed.id)))
                        .execute(connection)?;
                    diesel::delete(accounts::table.find(removed.id)).execute(connection)?;
                    diesel::QueryResult::Ok(Some((
                        removed,
                        under_it.into_iter().map(|(_, row)| login(row)).collect(),
                        noted,
                    )))
                })
                .context("remove an Account")
        })
        .await
    }

    /// Whether the operator has removed a Login whose removal the Relay has
    /// yet to forget.
    pub(crate) async fn any_removed(&self) -> Result<bool> {
        self.run(|connection| {
            diesel::select(diesel::dsl::exists(
                removed_logins::table.select(removed_logins::id),
            ))
            .get_result(connection)
            .context("look for Logins the operator has removed")
        })
        .await
    }

    /// The removals of Logins the operator has made and the Relay has yet to
    /// forget, numbered after `after`, in the order they were made, no more
    /// than `limit` of them: each by its number, with the identity key of
    /// the Login it removed.
    pub(crate) async fn removed_after(
        &self,
        after: i64,
        limit: usize,
    ) -> Result<Vec<(i64, Vec<u8>)>> {
        let limit = i64::try_from(limit).unwrap_or(i64::MAX);
        self.run(move |connection| {
            removed_logins::table
                .filter(removed_logins::id.gt(after))
                .order(removed_logins::id)
                .limit(limit)
                .select((removed_logins::id, removed_logins::server_key))
                .load(connection)
                .context("read the Logins the operator has removed")
        })
        .await
    }

    /// Forgets the removals numbered `numbers`, once what stood on the Logins
    /// they removed has been cut — which the operator's command line, waiting
    /// on them, takes as the Relay's word that it has.
    pub(crate) async fn forget_removed(&self, numbers: Vec<i64>) -> Result<()> {
        self.run(move |connection| {
            diesel::delete(removed_logins::table.filter(removed_logins::id.eq_any(numbers)))
                .execute(connection)
                .map(drop)
                .context("forget the Logins the operator removed, as cut")
        })
        .await
    }

    /// Whether any of the removals numbered `numbers` is still to be cut by
    /// the Relay running on the records.
    pub(crate) async fn any_still_removed(&self, numbers: Vec<i64>) -> Result<bool> {
        self.run(move |connection| {
            for numbers in numbers.chunks(REMOVALS_ASKED_AFTER_AT_ONCE) {
                let standing = diesel::select(diesel::dsl::exists(
                    removed_logins::table
                        .filter(removed_logins::id.eq_any(numbers))
                        .select(removed_logins::id),
                ))
                .get_result::<bool>(connection)
                .context("ask after the Logins the operator has removed")?;
                if standing {
                    return Ok(true);
                }
            }
            Ok(false)
        })
        .await
    }

    async fn run<T: Send + 'static>(
        &self,
        query: impl FnOnce(&mut SqliteConnection) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let connection = self.connection.clone();
        tokio::task::spawn_blocking(move || {
            let mut connection = connection
                .lock()
                .expect("the Relay's database lock is not poisoned");
            query(&mut connection)
        })
        .await
        .context("the Relay's database task ended")?
    }
}

/// The columns a [`Login`] is read from, as a [`LoginRow`].
const LOGIN_COLUMNS: (
    logins::account_id,
    logins::fingerprint,
    logins::hostname,
    logins::formed_at,
) = (
    logins::account_id,
    logins::fingerprint,
    logins::hostname,
    logins::formed_at,
);

type LoginRow = (i64, String, String, i64);

fn login((account, fingerprint, hostname, formed_at): LoginRow) -> Login {
    Login {
        account,
        fingerprint,
        hostname,
        formed_at: UNIX_EPOCH + Duration::from_secs(u64::try_from(formed_at).unwrap_or(0)),
    }
}

/// An [`Account`] as it is read: its id, its identity's provider, subject
/// and username, and when it lapsed, where it has.
type AccountRow = (i64, String, String, String, Option<i64>);

fn account((id, provider, subject, username, lapsed_at): AccountRow) -> Account {
    Account {
        id,
        provider,
        subject,
        username,
        lapsed: lapsed_at.is_some(),
    }
}

fn every_account(connection: &mut SqliteConnection) -> diesel::QueryResult<Vec<Account>> {
    identities::table
        .inner_join(accounts::table)
        .order(accounts::id)
        .select((
            accounts::id,
            identities::provider,
            identities::subject,
            identities::username,
            accounts::lapsed_at,
        ))
        .load::<AccountRow>(connection)
        .map(|rows| rows.into_iter().map(account).collect())
}

fn every_login(connection: &mut SqliteConnection) -> diesel::QueryResult<Vec<Login>> {
    logins::table
        .order((logins::formed_at, logins::fingerprint))
        .select(LOGIN_COLUMNS)
        .load::<LoginRow>(connection)
        .map(|rows| rows.into_iter().map(login).collect())
}

/// Notes, at `now`, that what stands on the Logins tied to `keys`, which the
/// operator has removed, is to be cut: the number each removal is noted by.
fn note_removed(
    connection: &mut SqliteConnection,
    keys: &[Vec<u8>],
    now: i64,
) -> diesel::QueryResult<Vec<i64>> {
    keys.iter()
        .map(|key| {
            diesel::insert_into(removed_logins::table)
                .values((
                    removed_logins::server_key.eq(key),
                    removed_logins::removed_at.eq(now),
                ))
                .returning(removed_logins::id)
                .get_result(connection)
        })
        .collect()
}

fn sqlite_synchronous_mode() -> &'static str {
    if cfg!(test) {
        return "OFF";
    }
    if cfg!(debug_assertions) {
        static FAST_TEST_SYNC: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        if *FAST_TEST_SYNC.get_or_init(|| {
            std::env::var_os("NEXTEST").is_some()
                || std::env::var_os("SHAMAN_TEST_SQLITE_SYNCHRONOUS_OFF").is_some()
        }) {
            return "OFF";
        }
    }
    "NORMAL"
}

/// Configures a connection to the Relay's records at `path` as the Relay
/// keeps them, refusing those a newer Relay has carried further forward than
/// this one knows how to read.
fn connect(path: &Path) -> Result<SqliteConnection> {
    let url = path
        .to_str()
        .with_context(|| format!("the Relay's database path {path:?} is not UTF-8"))?;
    let mut connection = SqliteConnection::establish(url)
        .with_context(|| format!("open the Relay's database {path:?}"))?;
    connection
        .batch_execute(&format!(
            "PRAGMA busy_timeout = {BUSY_TIMEOUT_MS}; PRAGMA journal_mode = WAL; \
             PRAGMA synchronous = {}; PRAGMA foreign_keys = ON;",
            sqlite_synchronous_mode()
        ))
        .context("configure the Relay's database")?;
    if let Some(unknown) = unknown_migration(&mut connection)? {
        anyhow::bail!(
            "the Relay's database {path:?} has been carried forward by a newer Relay than this \
             one, to a version this one does not know ({unknown}); run a Relay at least that new \
             on it"
        );
    }
    Ok(connection)
}

/// The first version the records were carried forward to that this Relay
/// does not know — one a newer Relay carried them to — where there is one.
fn unknown_migration(connection: &mut SqliteConnection) -> Result<Option<String>> {
    let known = MigrationSource::<Sqlite>::migrations(&MIGRATIONS)
        .map_err(|error| anyhow::anyhow!("read the Relay's own migrations: {error}"))?
        .iter()
        .map(|migration| migration.name().version().to_string())
        .collect::<HashSet<_>>();
    let applied = connection.applied_migrations().map_err(|error| {
        anyhow::anyhow!("read how far the Relay's database has been carried: {error}")
    })?;
    Ok(applied
        .into_iter()
        .map(|version| version.to_string())
        .filter(|version| !known.contains(version))
        .min())
}

/// The Accounts that stand: not lapsed, and logged in as since `since`, in
/// seconds since the Unix epoch.
#[diesel::dsl::auto_type]
fn stands(since: i64) -> _ {
    accounts::lapsed_at
        .is_null()
        .and(accounts::logged_in_at.gt(since))
}

/// `fresh_since`, a time an Account must have been logged in as since, in
/// seconds since the Unix epoch: the earliest there are, where it need not.
fn since(fresh_since: Option<SystemTime>) -> i64 {
    fresh_since.map_or(i64::MIN, unix_seconds)
}

fn unix_seconds(time: SystemTime) -> i64 {
    time.duration_since(UNIX_EPOCH)
        .map(|since| i64::try_from(since.as_secs()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

/// Canonical DER prefix of a legacy `unstable-1` P-256 `SubjectPublicKeyInfo`
/// (uncompressed 65-byte point, 91 bytes total).
const LEGACY_P256_SPKI_PREFIX: [u8; 27] = [
    0x30, 0x59, 0x30, 0x13, 0x06, 0x07, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01, 0x06, 0x08, 0x2a,
    0x86, 0x48, 0xce, 0x3d, 0x03, 0x01, 0x07, 0x03, 0x42, 0x00, 0x04,
];

/// Canonical DER prefix of a legacy `unstable-1` P-384 `SubjectPublicKeyInfo`
/// (uncompressed 97-byte point, 120 bytes total).
const LEGACY_P384_SPKI_PREFIX: [u8; 24] = [
    0x30, 0x76, 0x30, 0x10, 0x06, 0x07, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01, 0x06, 0x05, 0x2b,
    0x81, 0x04, 0x00, 0x22, 0x03, 0x62, 0x00, 0x04,
];

/// Canonical DER prefix of a legacy `unstable-1` Ed25519 `SubjectPublicKeyInfo`
/// (32-byte key, 44 bytes total).
const LEGACY_ED25519_SPKI_PREFIX: [u8; 12] = [
    0x30, 0x2a, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x03, 0x21, 0x00,
];

/// Positively identifies a pre-break `unstable-1` DER `SubjectPublicKeyInfo`
/// (standalone P-256, P-384, or Ed25519) for startup purge only — never used
/// for signature verification or authentication (ADR-0117).
fn is_legacy_unstable1_spki(bytes: &[u8]) -> bool {
    (bytes.len() == 91 && bytes.starts_with(&LEGACY_P256_SPKI_PREFIX))
        || (bytes.len() == 120 && bytes.starts_with(&LEGACY_P384_SPKI_PREFIX))
        || (bytes.len() == 44 && bytes.starts_with(&LEGACY_ED25519_SPKI_PREFIX))
}

/// Computes the pre-break `unstable-1` un-domain-separated BLAKE3 hex
/// fingerprint of a legacy DER `SubjectPublicKeyInfo` strictly for positive
/// identification during [`Store::purge_legacy_logins`] (ADR-0117).
fn legacy_unstable1_fingerprint(bytes: &[u8]) -> String {
    blake3::hash(bytes).to_hex().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn identity(subject: &str, username: &str) -> Identity {
        Identity {
            subject: subject.to_owned(),
            username: username.to_owned(),
        }
    }

    impl Store {
        /// Records a login as [`Store::record_login`] does, under a cap on
        /// Logins no test reaches.
        async fn record(
            &self,
            provider: &str,
            identity: Identity,
            server_key: &[u8],
            hostname: String,
            now: SystemTime,
        ) -> Result<Recorded> {
            let recorded = self
                .record_login(
                    provider,
                    identity,
                    server_key,
                    hostname,
                    now,
                    crate::LOGINS_PER_ACCOUNT,
                )
                .await?;
            Ok(recorded.expect("the Account has room for the Login"))
        }
    }

    #[tokio::test]
    async fn an_account_at_its_cap_records_no_login_but_one_its_key_holds_there_already() {
        let directory = tempfile::tempdir().unwrap();
        let store = Store::open(&directory.path().join("relay.db")).unwrap();
        let now = UNIX_EPOCH + Duration::from_secs(1_800_000_000);
        let two = NonZeroU32::new(2).unwrap();
        let record = |subject: &'static str, key: &'static [u8], at: SystemTime| {
            store.record_login(
                "github",
                identity(subject, "octo"),
                key,
                "box".into(),
                at,
                two,
            )
        };
        for key in [&b"laptop"[..], b"workstation", b"stranger"] {
            let subject = if key == b"stranger" { "99" } else { "17" };
            assert!(record(subject, key, now).await.unwrap().is_some());
        }
        let octo = account(&store, "17").await;
        store.lapse(octo.id, now, None).await.unwrap();

        let later = now + Duration::from_secs(60);
        for key in [&b"tablet"[..], b"stranger"] {
            assert!(
                record("17", key, later).await.unwrap().is_none(),
                "a third Login, or one moved from another Account, is past the cap"
            );
        }
        assert_eq!(
            store.logins().await.unwrap().len(),
            3,
            "nothing is recorded"
        );
        assert!(account(&store, "17").await.lapsed, "nor restored");
        assert!(store.standing(b"stranger", None).await.unwrap().is_some());

        assert!(
            record("17", b"laptop", later).await.unwrap().is_some(),
            "a key holding a Login under the Account logs in again in its place"
        );
        assert!(!account(&store, "17").await.lapsed);
        assert!(store.forget(b"workstation").await.unwrap());
        assert!(record("17", b"tablet", later).await.unwrap().is_some());
    }

    #[tokio::test]
    async fn the_logins_under_an_account_are_read_latest_formed_first_and_within_a_bound() {
        let directory = tempfile::tempdir().unwrap();
        let store = Store::open(&directory.path().join("relay.db")).unwrap();
        let now = UNIX_EPOCH + Duration::from_secs(1_800_000_000);
        for (key, subject, formed) in [
            (&b"first"[..], "17", 0),
            (b"second", "17", 1),
            (b"third", "17", 2),
            (b"asker", "17", 3),
            (b"stranger", "99", 4),
        ] {
            store
                .record_login(
                    "github",
                    identity(subject, "octo"),
                    key,
                    String::from_utf8(key.to_vec()).unwrap(),
                    now + Duration::from_secs(formed),
                    crate::LOGINS_PER_ACCOUNT,
                )
                .await
                .unwrap();
        }
        let octo = account(&store, "17").await;
        let names = |logins: Vec<(Vec<u8>, String)>| {
            logins.into_iter().map(|(_, name)| name).collect::<Vec<_>>()
        };

        assert_eq!(
            names(store.logins_under(octo.id, b"asker", 16).await.unwrap()),
            ["third", "second", "first"],
            "the asker's own Login and another Account's stand apart"
        );
        assert_eq!(
            names(store.logins_under(octo.id, b"asker", 2).await.unwrap()),
            ["third", "second"]
        );
    }

    #[tokio::test]
    async fn an_identity_is_one_account_however_its_name_changes_and_each_key_holds_one_login() {
        let directory = tempfile::tempdir().unwrap();
        let store = Store::open(&directory.path().join("relay.db")).unwrap();
        let now = UNIX_EPOCH + Duration::from_secs(1_800_000_000);

        store
            .record(
                "github",
                identity("17", "octo"),
                b"laptop",
                "laptop".into(),
                now,
            )
            .await
            .unwrap();
        let renamed = store
            .record(
                "github",
                identity("17", "octocat"),
                b"workstation",
                "workstation".into(),
                now,
            )
            .await
            .unwrap();
        assert_eq!(renamed.account.username, "octocat");
        store
            .record(
                "github",
                identity("99", "octo"),
                b"stranger",
                "box".into(),
                now,
            )
            .await
            .unwrap();

        let accounts = store.accounts().await.unwrap();
        assert_eq!(
            accounts.len(),
            2,
            "a name taken by another identity is another Account"
        );
        assert_eq!(
            (accounts[0].subject.as_str(), accounts[0].username.as_str()),
            ("17", "octocat")
        );
        assert_eq!(accounts[1].subject, "99");
        let logins = store.logins().await.unwrap();
        assert_eq!(logins.len(), 3);
        assert_eq!(
            logins
                .iter()
                .filter(|login| login.account == accounts[0].id)
                .count(),
            2
        );

        store
            .record(
                "github",
                identity("99", "octo"),
                b"laptop",
                "laptop again".into(),
                now,
            )
            .await
            .unwrap();
        let logins = store.logins().await.unwrap();
        assert_eq!(
            logins.len(),
            3,
            "a key logging in again forms its Login anew"
        );
        let laptop = logins
            .iter()
            .find(|login| login.fingerprint == legacy_unstable1_fingerprint(b"laptop"))
            .unwrap();
        assert_eq!(laptop.account, accounts[1].id);
        assert_eq!(laptop.hostname, "laptop again");
        assert_eq!(
            store.standing(b"laptop", None).await.unwrap(),
            Some((
                laptop.account,
                shaman_relay_protocol::Account {
                    provider: "github".to_owned(),
                    username: "octo".to_owned(),
                }
            ))
        );

        assert!(store.forget(b"laptop").await.unwrap());
        assert!(!store.forget(b"laptop").await.unwrap());
        assert_eq!(store.standing(b"laptop", None).await.unwrap(), None);
        assert_eq!(
            store.accounts().await.unwrap().len(),
            2,
            "forgetting a Login keeps its Account"
        );
    }

    #[tokio::test]
    async fn the_records_outlast_the_relay_that_wrote_them() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("relay.db");
        let formed_at = UNIX_EPOCH + Duration::from_secs(1_800_000_000);
        Store::open(&path)
            .unwrap()
            .record(
                "github",
                identity("17", "octo"),
                b"key",
                "laptop".into(),
                formed_at,
            )
            .await
            .unwrap();

        let reopened = Store::open(&path).unwrap();
        let logins = reopened.logins().await.unwrap();
        assert_eq!(logins.len(), 1);
        assert_eq!(logins[0].formed_at, formed_at);
        assert!(reopened.standing(b"key", None).await.unwrap().is_some());
    }

    async fn account(store: &Store, subject: &str) -> Account {
        store
            .accounts()
            .await
            .unwrap()
            .into_iter()
            .find(|account| account.subject == subject)
            .unwrap()
    }

    #[tokio::test]
    async fn a_lapsed_account_refuses_its_logins_forgets_nothing_and_one_fresh_login_restores_them_all()
     {
        let directory = tempfile::tempdir().unwrap();
        let store = Store::open(&directory.path().join("relay.db")).unwrap();
        let now = UNIX_EPOCH + Duration::from_secs(1_800_000_000);
        for (subject, key) in [("17", "laptop"), ("17", "workstation"), ("99", "stranger")] {
            store
                .record(
                    "github",
                    identity(subject, "name"),
                    key.as_bytes(),
                    key.into(),
                    now,
                )
                .await
                .unwrap();
        }
        let octo = account(&store, "17").await;

        let mut cut = store
            .lapse(octo.id, now, None)
            .await
            .unwrap()
            .expect("a standing Account lapses");
        cut.sort();
        assert_eq!(cut, [b"laptop".to_vec(), b"workstation".to_vec()]);
        for key in ["laptop", "workstation"] {
            assert_eq!(store.standing(key.as_bytes(), None).await.unwrap(), None);
            assert_eq!(store.account_of(key.as_bytes(), None).await.unwrap(), None);
        }
        assert!(
            store
                .parties(b"laptop", b"workstation", octo.id, None)
                .await
                .unwrap()
                .is_none()
        );
        assert!(store.standing(b"stranger", None).await.unwrap().is_some());
        assert!(account(&store, "17").await.lapsed);
        assert_eq!(
            store.logins().await.unwrap().len(),
            3,
            "nothing is forgotten"
        );
        assert_eq!(
            store
                .standing_accounts()
                .await
                .unwrap()
                .iter()
                .map(|account| account.identity.subject.as_str())
                .collect::<Vec<_>>(),
            ["99"],
            "a lapsed Account is checked no more"
        );
        assert_eq!(store.lapse(octo.id, now, None).await.unwrap(), None);

        let restored = store
            .record(
                "github",
                identity("17", "octo"),
                b"laptop",
                "laptop".into(),
                now,
            )
            .await
            .unwrap();
        assert_eq!(restored.id, octo.id);
        assert!(!account(&store, "17").await.lapsed);
        assert!(
            store
                .standing(b"workstation", None)
                .await
                .unwrap()
                .is_some(),
            "one fresh login restores every Login under the Account"
        );
    }

    #[tokio::test]
    async fn a_login_stands_only_where_its_account_was_logged_in_as_since_a_fresh_login_is_required()
     {
        let directory = tempfile::tempdir().unwrap();
        let store = Store::open(&directory.path().join("relay.db")).unwrap();
        let logged_in = UNIX_EPOCH + Duration::from_secs(1_800_000_000);
        let second = Duration::from_secs(1);
        store
            .record(
                "github",
                identity("17", "octo"),
                b"laptop",
                "laptop".into(),
                logged_in,
            )
            .await
            .unwrap();
        assert!(
            store
                .standing(b"laptop", Some(logged_in - second))
                .await
                .unwrap()
                .is_some()
        );
        assert_eq!(
            store.standing(b"laptop", Some(logged_in)).await.unwrap(),
            None
        );
        let read = store.standing_accounts().await.unwrap().remove(0);
        assert!(!read.is_due(Some(logged_in - second)) && read.is_due(Some(logged_in)));
        assert!(
            !read.is_due(None),
            "nothing is due where no fresh login is required"
        );

        // Logged in as afresh after it was found due, it is no longer due.
        store
            .record(
                "github",
                identity("17", "octo"),
                b"workstation",
                "workstation".into(),
                logged_in + second,
            )
            .await
            .unwrap();
        assert_eq!(
            store
                .lapse(read.id, logged_in + second, Some(read.logged_in_at))
                .await
                .unwrap(),
            None
        );
        assert!(!account(&store, "17").await.lapsed);
    }

    #[tokio::test]
    async fn records_written_before_accounts_could_lapse_are_carried_forward_standing() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("relay.db");
        let mut connection = SqliteConnection::establish(path.to_str().unwrap()).unwrap();
        connection.run_next_migration(MIGRATIONS).unwrap();
        connection
            .batch_execute(
                "INSERT INTO accounts (id, created_at) VALUES (1, 100);
                 INSERT INTO identities (provider, subject, username, account_id)
                     VALUES ('github', '17', 'octo', 1);
                 INSERT INTO logins (server_key, fingerprint, account_id, hostname, formed_at)
                     VALUES (x'6b6579', 'fingerprint', 1, 'laptop', 1000);",
            )
            .unwrap();
        drop(connection);

        let store = Store::open(&path).unwrap();
        assert!(!account(&store, "17").await.lapsed);
        let at = |seconds| Some(UNIX_EPOCH + Duration::from_secs(seconds));
        assert!(store.standing(b"key", at(999)).await.unwrap().is_some());
        assert_eq!(
            store.standing(b"key", at(1000)).await.unwrap(),
            None,
            "the Account was last logged in as when its latest Login was formed"
        );
    }

    /// Records written while an Account's id could be given again are
    /// carried forward whole — every id, identity, Login and lapse as it
    /// was, and each Login and identity still taken with its Account — and
    /// from then on no id is given again, the latest Account's included.
    #[tokio::test]
    async fn records_written_while_account_ids_could_be_reused_keep_their_ids_and_reuse_none() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("relay.db");
        let mut connection = SqliteConnection::establish(path.to_str().unwrap()).unwrap();
        connection
            .batch_execute("PRAGMA foreign_keys = ON;")
            .unwrap();
        while connection
            .pending_migrations(MIGRATIONS)
            .unwrap()
            .first()
            .is_some_and(|next| next.name().to_string() != "20261008000000_never_reuse_account_ids")
        {
            connection.run_next_migration(MIGRATIONS).unwrap();
        }
        connection
            .batch_execute(
                "INSERT INTO accounts (id, created_at, logged_in_at, lapsed_at)
                     VALUES (3, 100, 1000, NULL), (7, 200, 2000, 2500);
                 INSERT INTO identities (provider, subject, username, account_id)
                     VALUES ('github', '17', 'octo', 3), ('github', '99', 'hubot', 7);
                 INSERT INTO logins (server_key, fingerprint, account_id, hostname, formed_at)
                     VALUES (x'01', 'laptop-fingerprint', 3, 'laptop', 1000),
                            (x'02', 'workstation-fingerprint', 3, 'workstation', 1100),
                            (x'03', 'tablet-fingerprint', 7, 'tablet', 2000);
                 INSERT INTO removed_logins (server_key, removed_at) VALUES (x'04', 2600);",
            )
            .unwrap();
        drop(connection);

        let store = Store::open(&path).unwrap();
        let accounts = store.accounts().await.unwrap();
        assert_eq!(
            accounts
                .iter()
                .map(|account| (account.id, account.subject.as_str(), account.lapsed))
                .collect::<Vec<_>>(),
            [(3, "17", false), (7, "99", true)]
        );
        let logins = store.logins().await.unwrap();
        assert_eq!(
            logins
                .iter()
                .map(|login| (login.account, login.hostname.as_str()))
                .collect::<Vec<_>>(),
            [(3, "laptop"), (3, "workstation"), (7, "tablet")]
        );
        assert!(store.standing(b"\x01", None).await.unwrap().is_some());
        assert_eq!(
            store.removed_after(0, 10).await.unwrap().len(),
            1,
            "a removal not yet cut stays to be cut"
        );

        let removed = store
            .remove_account("github", "99", UNIX_EPOCH)
            .await
            .unwrap()
            .expect("hubot's Account is there to remove");
        assert_eq!(removed.0.id, 7);
        let formed = store
            .record(
                "github",
                identity("42", "newcomer"),
                b"phone",
                "phone".into(),
                UNIX_EPOCH,
            )
            .await
            .unwrap();
        assert_eq!(formed.id, 8, "the latest Account's id is not given again");
        assert!(
            store
                .remove_account("github", "17", UNIX_EPOCH)
                .await
                .unwrap()
                .is_some()
        );
        assert_eq!(
            store.logins().await.unwrap().len(),
            1,
            "an Account's Logins go with it"
        );
    }

    #[tokio::test]
    async fn purging_legacy_logins_is_idempotent_and_preserves_accounts_pins_and_v2_records() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("relay.db")).unwrap();

        // Seed admission name pins, an account with legacy P-256 logins, and a legacy removal record.
        store
            .keep_names(
                "github",
                vec![("octocat".to_owned(), "42".to_owned())],
                vec![("acme".to_owned(), "org-9".to_owned())],
                UNIX_EPOCH + Duration::from_secs(10),
            )
            .await
            .unwrap();
        let legacy_1 = rcgen::PublicKeyData::subject_public_key_info(
            &rcgen::KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256).unwrap(),
        );
        let legacy_2 = rcgen::PublicKeyData::subject_public_key_info(
            &rcgen::KeyPair::generate_for(&rcgen::PKCS_ED25519).unwrap(),
        );
        let rec_1 = store
            .record(
                "github",
                identity("42", "octocat"),
                &legacy_1,
                "old-laptop".to_owned(),
                UNIX_EPOCH + Duration::from_secs(20),
            )
            .await
            .unwrap();
        let _ = store
            .record(
                "github",
                identity("42", "octocat"),
                &legacy_2,
                "absent-box".to_owned(),
                UNIX_EPOCH + Duration::from_secs(25),
            )
            .await
            .unwrap();
        let (removed, _) = store
            .remove_login(
                &legacy_unstable1_fingerprint(&legacy_1),
                UNIX_EPOCH + Duration::from_secs(30),
            )
            .await
            .unwrap();
        assert_eq!(removed.len(), 1);

        // Also seed a current unstable-2 login and a current unstable-2 removal record.
        let signers = shaman_identity::testing::all_deterministic_signers([0x22; 32]);
        let current_active = signers[0].identity();
        let current_removed = signers[1].identity();
        let rec_v2 = store
            .record_login_v2(
                "github",
                identity("42", "octocat"),
                current_active,
                "pq-box".to_owned(),
                UNIX_EPOCH + Duration::from_secs(40),
                NonZeroU32::new(64).unwrap(),
            )
            .await
            .unwrap()
            .expect("v2 login fits");
        assert_eq!(rec_v2.id, rec_1.id, "reuses existing Account id");
        let _ = store
            .record_login_v2(
                "github",
                identity("42", "octocat"),
                current_removed,
                "pq-removed".to_owned(),
                UNIX_EPOCH + Duration::from_secs(41),
                NonZeroU32::new(64).unwrap(),
            )
            .await
            .unwrap()
            .expect("second v2 login fits");
        let _ = store
            .remove_login(
                &current_removed.fingerprint().to_hex(),
                UNIX_EPOCH + Duration::from_secs(42),
            )
            .await
            .unwrap();

        // First purge deletes only the legacy login (`absent-box`) and the legacy removal record (`old-laptop`).
        let first = store.purge_legacy_logins().await.unwrap();
        assert_eq!(
            first,
            LegacyPurgeReport {
                logins_removed: 1,
                removal_records_removed: 1,
            }
        );

        // The on-disk unstable-2 state now has only whole identities.
        // Reopen it in place as unstable-3 does, without rewriting trust.
        let before = store.removed_after(0, 10).await.unwrap();
        drop(store);
        let store = Store::open(&dir.path().join("relay.db")).unwrap();
        let second = store.purge_legacy_logins().await.unwrap();
        assert_eq!(second, LegacyPurgeReport::default());

        // Account, provider association, admission pins, and current v2 records all survive intact.
        let accounts = store.accounts().await.unwrap();
        assert_eq!(accounts.len(), 1);
        assert_eq!(accounts[0].id, rec_1.id);
        assert_eq!(accounts[0].provider, "github");
        assert_eq!(accounts[0].subject, "42");
        assert_eq!(accounts[0].username, "octocat");
        assert_eq!(
            store
                .named_users("github", vec!["octocat".to_owned()])
                .await
                .unwrap()
                .get("octocat")
                .map(String::as_str),
            Some("42")
        );
        assert_eq!(
            store
                .named_organizations("github", vec!["acme".to_owned()])
                .await
                .unwrap()
                .get("acme")
                .map(String::as_str),
            Some("org-9")
        );

        let logins = store.logins().await.unwrap();
        assert_eq!(logins.len(), 1);
        assert_eq!(logins[0].fingerprint, current_active.fingerprint().to_hex());
        assert_eq!(logins[0].hostname, "pq-box");

        let pending_removals = store.removed_after(0, 10).await.unwrap();
        assert_eq!(pending_removals.len(), 1);
        assert_eq!(pending_removals[0].1, current_removed.as_bytes());
        assert_eq!(pending_removals, before);
    }

    #[tokio::test]
    async fn purging_legacy_logins_preserves_unknown_format_unknown_strategy_and_damaged_v1_rows() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("relay.db")).unwrap();

        let legacy_p256 = rcgen::PublicKeyData::subject_public_key_info(
            &rcgen::KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256).unwrap(),
        );
        let rec = store
            .record(
                "github",
                identity("42", "octocat"),
                &legacy_p256,
                "legacy-p256".to_owned(),
                UNIX_EPOCH + Duration::from_secs(10),
            )
            .await
            .unwrap();

        // Future format (0x02), unknown strategy (0x01 0x04), and damaged current (0x01 0x03 truncated).
        let future_format_key = vec![0x02, 0x01, 0x30, 0x05, 0x01, 0x02, 0x03];
        let unknown_strategy_key = vec![0x01, 0x04, 0x30, 0x05, 0x04, 0x05, 0x06];
        let damaged_current_key = vec![0x01, 0x03, 0xde, 0xad, 0xbe, 0xef];

        let legacy_removed_key = rcgen::PublicKeyData::subject_public_key_info(
            &rcgen::KeyPair::generate_for(&rcgen::PKCS_ED25519).unwrap(),
        );
        let account_id = rec.id;
        let ff_clone = future_format_key.clone();
        let us_clone = unknown_strategy_key.clone();
        let dc_clone = damaged_current_key.clone();
        let lr_clone = legacy_removed_key.clone();
        store
            .run(move |connection| {
                for (key, fp, host) in [
                    (&ff_clone, "a".repeat(64), "future-format"),
                    (&us_clone, "b".repeat(64), "unknown-strategy"),
                    (&dc_clone, "c".repeat(64), "damaged-current"),
                ] {
                    diesel::insert_into(logins::table)
                        .values((
                            logins::server_key.eq(key),
                            logins::fingerprint.eq(&fp),
                            logins::account_id.eq(account_id),
                            logins::hostname.eq(host),
                            logins::formed_at.eq(20i64),
                        ))
                        .execute(connection)?;
                }
                for key in [&lr_clone, &ff_clone, &us_clone, &dc_clone] {
                    diesel::insert_into(removed_logins::table)
                        .values((
                            removed_logins::server_key.eq(key),
                            removed_logins::removed_at.eq(30i64),
                        ))
                        .execute(connection)?;
                }
                Ok(())
            })
            .await
            .unwrap();

        let report = store.purge_legacy_logins().await.unwrap();
        assert_eq!(
            report,
            LegacyPurgeReport {
                logins_removed: 1,
                removal_records_removed: 1,
            },
            "only positively identified legacy unstable-1 rows are removed"
        );

        // Second run is idempotent.
        assert_eq!(
            store.purge_legacy_logins().await.unwrap(),
            LegacyPurgeReport::default()
        );

        let surviving_logins: Vec<String> = store
            .logins()
            .await
            .unwrap()
            .into_iter()
            .map(|l| l.hostname)
            .collect();
        assert_eq!(
            surviving_logins,
            vec!["future-format", "unknown-strategy", "damaged-current"]
        );

        let surviving_removals: Vec<Vec<u8>> = store
            .removed_after(0, 10)
            .await
            .unwrap()
            .into_iter()
            .map(|(_, key)| key)
            .collect();
        assert_eq!(
            surviving_removals,
            vec![future_format_key, unknown_strategy_key, damaged_current_key]
        );
    }
}
