use std::{path::PathBuf, process::ExitCode};

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use shaman::{
    IdentityStoreChoice, LastStop,
    cli::{self, IdentityCommand, PreviewBrowserCommand, RelayCommand, ServeCommand, WslCommand},
    logging,
    login_start::{self, KeeperArguments, LoginStart, ServiceManagerStandIn},
    managed_client::{
        ManagedClient, ManagedClientConfig, ServerStatus, ServerStop, channel::Channel,
        running_administration, start_server, stop_server,
    },
    program::on_the_heap,
    server::{self, ServerConfig},
    wsl_helpers::{self, WslKeepArguments},
};
use shaman_tui as tui;

// Keep the marker in allocated storage so stripping debug information preserves
// it. Taking its address in main also prevents linker garbage collection.
#[used]
#[cfg_attr(target_os = "macos", unsafe(link_section = "__DATA,__shaman"))]
#[cfg_attr(not(target_os = "macos"), unsafe(link_section = ".shaman"))]
static BUILD_ID: [u8; 32] = shaman_build_id::generate!();

#[derive(Debug, Parser)]
#[command(name = "shaman", version, about)]
struct Cli {
    #[command(subcommand)]
    command: Option<CliCommand>,
}

#[derive(Debug, Subcommand)]
enum CliCommand {
    /// Starts and stops this channel's server, and says how it stands.
    Server {
        #[command(subcommand)]
        command: ServerCommand,
    },
    /// Manages this server's relays, as `/relay` does, for a machine with no one
    /// at its screen.
    #[command(after_help = cli::exit_status_help())]
    Relay {
        #[command(subcommand)]
        command: RelayCommand,
    },
    /// Issues invites to this server, as `/serve` does, for a machine with no one
    /// at its screen.
    #[command(after_help = cli::exit_status_help())]
    Serve {
        #[command(subcommand)]
        command: ServeCommand,
    },
    /// Checks for a newer Shaman and installs it, asking first where that restarts a running server or the desktop
    /// app. With a server running it is updated through that server; with none, none is started.
    #[command(after_help = cli::update_exit_status_help())]
    Update(cli::UpdateArguments),
    /// Discovers, sets up, and manages WSL2 distributions on Windows.
    #[cfg_attr(not(windows), command(hide = true))]
    Wsl {
        #[command(subcommand)]
        command: WslCommand,
    },
    #[command(name = "__server", hide = true)]
    InternalServer(ServerArguments),
    /// A Channel's Keeper, as a Login start runs it.
    #[command(name = login_start::KEEPER_COMMAND, hide = true)]
    Keeper(KeeperArguments),
    /// Applies the staged update the handoff names, as the currently installed build (ADR-0100); run detached by the
    /// Server, or by the desktop app on macOS.
    #[command(name = "__apply-update", hide = true)]
    ApplyUpdate {
        #[arg(long)]
        handoff: PathBuf,
    },
    /// Prints the build identity of the executable at `path`, or of this one, which the updater's test override keys
    /// each binary by: for a dry run of a release, and the rollback check of `docs/validation/0996-auto-update.md`.
    #[cfg(shaman_updater_test_override)]
    #[command(name = "__build-identity", hide = true)]
    BuildIdentity { path: Option<PathBuf> },
    /// The Broker over stdio, as an ACP Provider reaching MCP servers no other way launches it,
    /// its endpoint and token in its environment.
    #[command(name = shaman::broker_stdio::COMMAND, hide = true)]
    BrokerStdio,
    /// Sends Ctrl-C to all that share the console of a process, for a Server asking a hook to end.
    #[cfg(windows)]
    #[command(name = shaman::interrupt::COMMAND, hide = true)]
    Interrupt { process: u32 },
    /// Prints build, protocol, and ADR-0099 update-eligibility metadata as JSON without starting a Server.
    #[command(name = wsl_helpers::BUILD_INFO_COMMAND, hide = true)]
    BuildInfo,
    /// Long-lived WSL2 keepalive anchor launched under hidden `wsl.exe` on Windows (ADR-0104).
    #[command(name = wsl_helpers::WSL_KEEP_COMMAND, hide = true)]
    WslKeep(WslKeepArguments),
    /// Stdin-only internal helper enabling host-only WSL serving and issuing a WSL-only Invite (ADR-0008).
    #[command(name = wsl_helpers::WSL_ENABLE_SERVING_COMMAND, hide = true)]
    WslEnableServing,
    /// Stdin-only internal helper redeeming a Windows WSL-only Invite for pair-back (ADR-0008).
    #[command(name = wsl_helpers::WSL_REDEEM_COMMAND, hide = true)]
    WslRedeem,
}

/// What a launcher tells the Server it launches.
#[derive(Debug, clap::Args)]
struct ServerArguments {
    #[arg(long = "state-dir")]
    state_base_dir: PathBuf,
    #[arg(long = "data-dir")]
    data_base_dir: PathBuf,
    #[arg(long = "config-dir")]
    config_dir: Option<PathBuf>,
    #[arg(long)]
    channel: String,
    /// How often the server looks to see that it still stands for its
    /// channel, for tests that cannot wait out the default.
    #[arg(long, hide = true)]
    state_dir_check_interval_ms: Option<u64>,
    /// The channel's last manual stop as the launcher read it before
    /// launching this server: `none`, or the stopped instance's id. A
    /// stop recorded since ends this server once it is elected.
    #[arg(long, hide = true)]
    last_stop: Option<LastStop>,
    /// The software store a software-only identity key is kept in, as the
    /// launcher read `SHAMAN_IDENTITY_STORE`: `system` or `file`. Controls
    /// software storage alone and never bypasses hardware/hybrid selection.
    #[arg(long, hide = true)]
    identity_store: Option<IdentityStoreChoice>,
    /// Explicit `--identity hardware|hybrid|software` strategy forwarded by the
    /// launcher for first-use identity creation.
    #[arg(long, hide = true, value_enum)]
    identity_strategy: Option<cli::IdentityStrategyArg>,
    /// How long this server waits for the channel's election lock to come
    /// free, for tests that hold a server in its election.
    #[arg(long, hide = true)]
    election_handoff_ms: Option<u64>,
    /// How long this server's stop may take to let go gracefully of all
    /// it can abandon before it is cut short, for tests that hold a stop
    /// up and must not see it cut short meanwhile.
    #[arg(long, hide = true)]
    shutdown_deadline_ms: Option<u64>,
    /// How long past its deadline this server's stop may still take over
    /// the steps it never skips, for tests that see a stop held to its
    /// cutoff without waiting out the default.
    #[arg(long, hide = true)]
    shutdown_overrun_ms: Option<u64>,
    /// How long past its stop's deadline and overrun, or past its Server
    /// stopping, this process may run before its cutoff ends it, for
    /// tests that see it cut off without waiting out the default.
    #[arg(long, hide = true)]
    shutdown_cutoff_margin_ms: Option<u64>,
}

#[derive(Debug, Subcommand)]
enum ServerCommand {
    Start {
        /// Requests an exact strategy (`hardware`, `hybrid` or `software`) when
        /// creating this server's identity at first use.
        #[arg(long, value_enum)]
        identity: Option<cli::IdentityStrategyArg>,
        #[arg(long, hide = true)]
        startup_timeout_ms: Option<u64>,
        #[arg(long, hide = true)]
        election_handoff_ms: Option<u64>,
    },
    Status {
        #[command(flatten)]
        stand_in: ServiceManagerStandIn,
    },
    Stop {
        #[arg(long, hide = true)]
        stop_timeout_ms: Option<u64>,
        #[arg(long, hide = true)]
        health_check_timeout_ms: Option<u64>,
    },
    /// Start this channel's server whenever this user logs in.
    Install {
        #[command(flatten)]
        stand_in: ServiceManagerStandIn,
    },
    /// Stop starting this channel's server at login. A server running now is left running.
    Uninstall {
        #[command(flatten)]
        stand_in: ServiceManagerStandIn,
    },
    /// Says where this server's identity key is kept, and replaces it or starts again without it.
    /// It asks the running server, or works on its data directory where none runs.
    Identity {
        #[command(subcommand)]
        command: Option<IdentityCommand>,
    },
    /// Preinstalls and diagnoses this server's managed Chrome Headless Shell under its data
    /// directory, without starting a server.
    PreviewBrowser {
        #[command(subcommand)]
        command: Option<PreviewBrowserCommand>,
    },
}

/// The command line, `--version` naming the version this binary reports: its own, or under the updater's test
/// override the one the override gives it, which an update's smoke check holds the new binary to.
fn parse_cli() -> Cli {
    use clap::{CommandFactory, FromArgMatches};
    let version: &'static str = Box::leak(shaman::updater::reported_version().into_boxed_str());
    let matches = Cli::command().version(version).get_matches();
    Cli::from_arg_matches(&matches).unwrap_or_else(|error| error.exit())
}

fn main() -> Result<ExitCode> {
    std::hint::black_box(&BUILD_ID);
    shaman::program::run(asked, carry_out)
}

/// What this process was asked to do, or the status it ends with having done
/// something else.
fn asked() -> std::result::Result<Cli, ExitCode> {
    // A binary a test patched apart may be the desktop app's stand-in, or fail as a broken release would.
    #[cfg(shaman_updater_test_override)]
    if let Some(code) = shaman::updater::test_seam::instead() {
        return Err(code);
    }
    Ok(parse_cli())
}

/// Does what was asked. Each act with anything to it is made on the heap: in a
/// debug build this would otherwise hold a place for every one of them,
/// whichever was asked.
async fn carry_out(asked: std::result::Result<Cli, ExitCode>) -> Result<ExitCode> {
    let command = match asked {
        Ok(cli) => cli.command,
        Err(code) => return Ok(code),
    };
    let finished: Result<()> = match command {
        // These alone say how they exit.
        Some(CliCommand::BrokerStdio) => {
            return Ok(on_the_heap(shaman::broker_stdio::run).await);
        }
        #[cfg(windows)]
        Some(CliCommand::Interrupt { process }) => return Ok(shaman::interrupt::run(process)),
        Some(CliCommand::BuildInfo) => return Ok(wsl_helpers::run_build_info()),
        Some(CliCommand::WslKeep(arguments)) => {
            let config = default_client_config()?;
            return Ok(on_the_heap(|| wsl_helpers::run_wsl_keep(config, arguments)).await);
        }
        Some(CliCommand::WslEnableServing) => {
            let config = default_client_config()?;
            return Ok(on_the_heap(|| wsl_helpers::run_wsl_enable_serving(config)).await);
        }
        Some(CliCommand::WslRedeem) => {
            let config = default_client_config()?;
            return Ok(on_the_heap(|| wsl_helpers::run_wsl_redeem(config)).await);
        }
        Some(CliCommand::ApplyUpdate { handoff }) => {
            return Ok(on_the_heap(|| shaman::updater::run_from_handoff(&handoff)).await);
        }
        #[cfg(shaman_updater_test_override)]
        Some(CliCommand::BuildIdentity { path }) => {
            let identity = match path {
                Some(path) => shaman::build_identity::for_executable(path)?,
                None => shaman::build_identity::for_current_executable()?,
            };
            println!("{identity}");
            return Ok(ExitCode::SUCCESS);
        }
        Some(CliCommand::Relay { command }) => {
            let config = default_client_config()?;
            return Ok(ExitCode::from(
                on_the_heap(|| cli::relay(config, command)).await,
            ));
        }
        Some(CliCommand::Update(arguments)) => {
            let config = default_client_config()?;
            return Ok(ExitCode::from(
                on_the_heap(|| cli::update(config, arguments)).await,
            ));
        }
        Some(CliCommand::Serve { command }) => {
            let config = default_client_config()?;
            return Ok(ExitCode::from(
                on_the_heap(|| cli::serve(config, command)).await,
            ));
        }
        Some(CliCommand::Wsl { command }) => {
            #[cfg(not(windows))]
            {
                let _ = command;
                eprintln!("{}", cli::WSL_UNSUPPORTED_PLATFORM_MESSAGE);
                return Ok(ExitCode::from(cli::FAILED));
            }
            #[cfg(windows)]
            {
                let config = default_client_config()?;
                return Ok(ExitCode::from(
                    on_the_heap(|| cli::wsl(config, command)).await,
                ));
            }
        }
        Some(CliCommand::Server {
            command:
                ServerCommand::Start {
                    identity,
                    startup_timeout_ms,
                    election_handoff_ms,
                },
        }) => {
            let mut config = default_client_config()?;
            if let Some(strategy) = identity {
                let mut err = std::io::stderr();
                if let Err(code) = cli::enforce_identity_strategy_arg_for_this_build(
                    config.runtime().data_dir(),
                    Some(strategy),
                    &mut err,
                ) {
                    return Ok(ExitCode::from(code));
                }
                config = config.with_identity_strategy(strategy.into());
            }
            if let Some(timeout_ms) = startup_timeout_ms {
                config = config.with_startup_timeout(std::time::Duration::from_millis(timeout_ms));
            }
            if let Some(handoff_ms) = election_handoff_ms {
                config = config.with_election_handoff(std::time::Duration::from_millis(handoff_ms));
            }
            let health = on_the_heap(|| start_server(&config)).await?;
            println!(
                "Shaman server ready (pid {}, instance {})",
                health.identity.pid, health.identity.instance_id
            );
            Ok(())
        }
        Some(CliCommand::Server {
            command: ServerCommand::Status { stand_in },
        }) => {
            let config = default_client_config()?;
            let (status, administration) = on_the_heap(|| running_administration(&config)).await?;
            let login_start = match LoginStart::for_this_user(config.channel(), stand_in) {
                Ok(login_start) => login_start.standing(),
                Err(error) => login_start::Standing::Unknown(format!("{error:#}")),
            };
            if matches!(status, ServerStatus::Ready(_)) {
                println!("{status}");
                println!("{login_start}");
                if let Some(administration) = administration {
                    println!(
                        "{}",
                        on_the_heap(|| cli::identity_line(&administration)).await
                    );
                    for line in on_the_heap(|| cli::serving_status_lines(&administration)).await {
                        println!("{line}");
                    }
                    for line in
                        on_the_heap(|| cli::remote_connectivity_status_lines(&administration)).await
                    {
                        println!("{line}");
                    }
                }
                Ok(())
            } else {
                println!("{login_start}");
                anyhow::bail!(status)
            }
        }
        Some(CliCommand::Server {
            command:
                ServerCommand::Stop {
                    stop_timeout_ms,
                    health_check_timeout_ms,
                },
        }) => {
            let mut config = default_client_config()?;
            if let Some(timeout_ms) = stop_timeout_ms {
                config = config.with_stop_timeout(std::time::Duration::from_millis(timeout_ms));
            }
            if let Some(timeout_ms) = health_check_timeout_ms {
                config =
                    config.with_health_check_timeout(std::time::Duration::from_millis(timeout_ms));
            }
            match on_the_heap(|| stop_server(&config)).await? {
                ServerStop::Stopped(health) => println!(
                    "Shaman server stopped (pid {}, instance {})",
                    health.identity.pid, health.identity.instance_id
                ),
                ServerStop::NoneRunning => println!(
                    "No Shaman server was running on the `{}` channel. A stop is recorded, so none \
                     is restarted until the next login or `shaman server start`.",
                    config.channel()
                ),
            }
            Ok(())
        }
        Some(CliCommand::Server {
            command: ServerCommand::Identity { command },
        }) => {
            let config = default_client_config()?;
            return Ok(ExitCode::from(
                on_the_heap(|| cli::identity(config, command)).await,
            ));
        }
        Some(CliCommand::Server {
            command: ServerCommand::PreviewBrowser { command },
        }) => {
            let config = default_client_config()?;
            return Ok(ExitCode::from(
                on_the_heap(|| cli::preview_browser(config, command)).await,
            ));
        }
        Some(CliCommand::Server {
            command: ServerCommand::Install { stand_in },
        }) => {
            print!(
                "{}",
                login_start::install(&default_client_config()?, stand_in)?
            );
            Ok(())
        }
        Some(CliCommand::Server {
            command: ServerCommand::Uninstall { stand_in },
        }) => {
            print!(
                "{}",
                login_start::uninstall(default_client_config()?.channel(), stand_in)?
            );
            Ok(())
        }
        Some(CliCommand::Keeper(arguments)) => on_the_heap(|| arguments.keep()).await,
        Some(CliCommand::InternalServer(arguments)) => on_the_heap(|| keep_server(arguments)).await,
        None => on_the_heap(attach).await,
    };
    finished.map(|()| ExitCode::SUCCESS)
}

/// Runs the Server `arguments` describe until it is stopped, and ends the
/// process with it.
async fn keep_server(arguments: ServerArguments) -> Result<()> {
    let ServerArguments {
        state_base_dir,
        data_base_dir,
        config_dir,
        channel,
        state_dir_check_interval_ms,
        last_stop,
        identity_store,
        identity_strategy,
        election_handoff_ms,
        shutdown_deadline_ms,
        shutdown_overrun_ms,
        shutdown_cutoff_margin_ms,
    } = arguments;
    // The launcher made the state and data directories just before
    // launching this server, so a server that finds either missing was
    // launched into a directory removed since, and never makes it again.
    let mut config = ServerConfig::new(state_base_dir, channel)?
        .with_data_dir(data_base_dir)
        .launched_into_existing_dirs();
    if let Some(config_dir) = config_dir {
        config = config.with_config_dir(config_dir);
    }
    if let Some(last_stop) = last_stop {
        config = config.launched_after(last_stop);
    }
    if let Some(identity_store) = identity_store {
        config = config.with_identity_store(identity_store);
    }
    if let Some(identity_strategy) = identity_strategy {
        config = config.with_identity_strategy(identity_strategy.into());
    }
    let log_guard =
        logging::init(&config, logging::Role::Server).context("initialize server logging")?;
    // Before anything is spawned: every Provider process and Git
    // command holds descriptors of the Server's.
    shaman::open_files::raise_limit();
    let signals = server::ShutdownSignals::listen()?;
    let mut timings = server::ServerTimings::default();
    if let Some(interval_ms) = state_dir_check_interval_ms {
        timings =
            timings.with_state_dir_check_interval(std::time::Duration::from_millis(interval_ms));
    }
    if let Some(handoff_ms) = election_handoff_ms {
        timings.election_handoff = std::time::Duration::from_millis(handoff_ms);
    }
    if let Some(deadline_ms) = shutdown_deadline_ms {
        timings.shutdown_deadline = std::time::Duration::from_millis(deadline_ms);
    }
    if let Some(overrun_ms) = shutdown_overrun_ms {
        timings.shutdown_overrun = std::time::Duration::from_millis(overrun_ms);
    }
    if let Some(margin_ms) = shutdown_cutoff_margin_ms {
        timings.shutdown_cutoff_margin = std::time::Duration::from_millis(margin_ms);
    }
    // Started after the signals are listened for, and before the
    // Server is spawned: a signal from here on holds the process to
    // its cutoff, whatever becomes of the runtime.
    let cutoff =
        server::ProcessCutoff::start(&timings).context("start keeping the server's cutoff")?;
    let server = on_the_heap(|| server::spawn_on_this_machine(config, timings)).await?;
    server.on_stopping({
        let cutoff = cutoff.clone();
        move |began| cutoff.stop_began(began)
    });
    let stopped = on_the_heap(|| server.run_until_signalled(signals)).await;
    // What is left — reporting how the stop went, to a stderr a
    // managed client points into the state directory, and flushing
    // the Log there — has the cutoff's margin, so a directory that
    // does not answer cannot keep a stopped Server's process alive.
    cutoff.server_stopped();
    if let Err(error) = &stopped {
        eprintln!("Error: {error:?}");
    }
    // The process ends here rather than returning through the
    // runtime, whose shutdown waits out every blocking task still
    // running: one waiting on a state directory that does not answer
    // would keep a stopped Server's process alive for as long. The
    // Log is flushed first.
    drop(log_guard);
    std::process::exit(i32::from(stopped.is_err()))
}

/// Runs the TUI over this channel's Server, starting it where none runs.
async fn attach() -> Result<()> {
    let config = default_client_config()?;
    // What an update set aside beside this install and could not remove while it ran.
    shaman::managed_client::update_leftovers::sweep_beside_current_executable(config.data_dir());
    let log_guard = logging::init(config.runtime(), logging::Role::Client)
        .context("initialize client logging")?;
    let updates_dir = config.data_dir().join("updates");
    let client = on_the_heap(|| ManagedClient::connect(config.for_app()))
        .await
        .context("prepare the managed Shaman server connection")?;
    match on_the_heap(|| tui::run(client, Some(updates_dir))).await? {
        tui::RunEnd::Left => Ok(()),
        tui::RunEnd::Updated { handoff, installed } => {
            tracing::info!(?installed, "handing over to the updated shaman");
            // `exec` runs no destructors: the Log is flushed first.
            drop(log_guard);
            tui::hand_over(handoff, installed.as_deref(), exec, &mut std::io::stdout());
            Ok(())
        }
    }
}

/// Replaces this process with what `command` runs, returning only where that
/// failed.
#[cfg(unix)]
fn exec(command: &mut std::process::Command) -> std::io::Error {
    std::os::unix::process::CommandExt::exec(command)
}

/// Nothing replaces a process off Unix, so the TUI leaves instead.
#[cfg(not(unix))]
fn exec(_command: &mut std::process::Command) -> std::io::Error {
    std::io::Error::from(std::io::ErrorKind::Unsupported)
}

fn default_client_config() -> Result<ManagedClientConfig> {
    // The Channel's choice is handed over unchecked, with no `?`: a bad `SHAMAN_CHANNEL` fails
    // the configuration only once its other variables are read, so a bad `SHAMAN_IDENTITY_STORE`
    // is told first, as `a_channel_no_channel_may_be_named_fails_the_command_in_its_own_words`
    // in `tests/cli_integration.rs` holds.
    ManagedClientConfig::for_this_user(Channel::from_environment())
}
