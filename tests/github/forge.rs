//! A Forge over a fake GitHub, for the suites here: reached at the fake in
//! place of the host it stands in for, reading credentials from an
//! environment the test fixes and running a `gh` the test names, by
//! millisecond-scale timings.

use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

use shaman::{
    forge::{Forge, ForgeAccess, ForgeHost, ForgeTimings},
    protocol::{ForgeHostConfig, ForgeSettings},
    server::ServerClock,
};

use crate::support::fake_github::{FakeGithub, Flavor};

/// The Forge Host a fake of `flavor` stands in for, and the authority its
/// API is reached at.
pub fn host_of(flavor: Flavor) -> (&'static str, &'static str) {
    match flavor {
        Flavor::DotCom => ("github.com", "api.github.com"),
        Flavor::GheCom => ("acme.ghe.com", "api.acme.ghe.com"),
        Flavor::Enterprise => ("ghe.example.test", "ghe.example.test"),
    }
}

pub fn host(name: &str) -> ForgeHost {
    ForgeHost::parse(name).expect("a host name")
}

/// Timings of milliseconds, but for how long what was learnt is
/// remembered, which a test moves past on a manual clock.
pub fn quick() -> ForgeTimings {
    ForgeTimings {
        request_timeout: Duration::from_secs(5),
        long_request_timeout: Duration::from_secs(5),
        gh_timeout: Duration::from_secs(5),
        secret_store_timeout: Duration::from_millis(200),
        ..ForgeTimings::default()
    }
}

/// Access reaching `fake`'s API in place of its host's, reading credentials
/// from `environment` alone and running no `gh` that exists.
pub fn access_to(fake: &FakeGithub, environment: &[(&str, &str)]) -> ForgeAccess {
    let (_, api) = host_of(fake.flavor());
    ForgeAccess::default()
        .for_loopback_fixtures()
        .with_origin(api, fake.origin())
        .with_environment(environment.iter().copied())
        .with_gh_program(missing_gh())
        .with_timings(quick())
}

/// A `gh` that is not installed.
pub fn missing_gh() -> std::path::PathBuf {
    std::env::temp_dir()
        .join("shaman-forge-tests-no-gh")
        .join("gh")
}

/// A Forge under test, its data directory, and the Forge Settings it reads,
/// which a test changes as a user would.
pub struct Fixture {
    pub forge: Forge,
    pub settings: Arc<Mutex<ForgeSettings>>,
    /// Where the Forge keeps the tokens saved for it, for as long as it runs.
    _data: tempfile::TempDir,
}

impl Fixture {
    pub fn new(access: ForgeAccess) -> Self {
        Self::on_clock(access, ServerClock::default())
    }

    pub fn on_clock(access: ForgeAccess, clock: ServerClock) -> Self {
        let data = tempfile::tempdir().expect("a data directory");
        let settings = Arc::new(Mutex::new(ForgeSettings::default()));
        let read = Arc::clone(&settings);
        let forge = Forge::new(access, clock, data.path(), move || {
            read.lock().unwrap().clone()
        });
        Self {
            forge,
            settings,
            _data: data,
        }
    }

    /// Has the Settings say `config` of `host`.
    pub fn configure(&self, host: &str, config: ForgeHostConfig) {
        self.settings
            .lock()
            .unwrap()
            .hosts
            .insert(host.to_owned(), config);
    }

    /// Has the Settings name `hosts`, each as its default.
    pub fn name_hosts<'a>(&self, hosts: impl IntoIterator<Item = &'a str>) {
        let mut settings = self.settings.lock().unwrap();
        for host in hosts {
            settings
                .hosts
                .insert(host.to_owned(), ForgeHostConfig::default());
        }
    }
}
