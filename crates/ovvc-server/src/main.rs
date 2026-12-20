use std::path::PathBuf;

use anyhow::{Context, Result, bail};
use clap::{Args, Parser, Subcommand};
use directories::ProjectDirs;
use ovvc_core::{EventId, GuildId, Identity};
use ovvc_server_core::{
    Host, ImportReport, ServerConfig, create_private_dir, import_bundle_with, read_manifest,
    run_relay, seal_bundle,
};
use tokio::sync::watch;

#[derive(Debug, Parser)]
#[command(
    name = "ovvc-server",
    version,
    about = "Optional relay server for ovvc"
)]
struct Cli {
    #[command(flatten)]
    global: Global,

    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Args)]
struct Global {
    /// Configuration file. Without one, defaults are used and `--data-dir`
    /// names the store.
    #[arg(long, global = true)]
    config: Option<PathBuf>,

    /// Path to the server identity seed.
    #[arg(long, global = true)]
    identity: Option<PathBuf>,

    /// Override the configured data directory.
    #[arg(long, global = true)]
    data_dir: Option<PathBuf>,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Run the relay and, when available, the guild host.
    Serve(ServeArgs),
    /// Create, import or list hosted guilds.
    Guild {
        #[command(subcommand)]
        command: GuildCommand,
    },
    /// Inspect the server identity.
    Identity {
        #[command(subcommand)]
        command: IdentityCommand,
    },
}

#[derive(Debug, Args)]
struct ServeArgs {
    /// Multiaddr to listen on for the relay. Overrides the configuration.
    #[arg(long)]
    listen: Vec<String>,

    /// Start the relay and no guild nodes.
    #[arg(long)]
    relay_only: bool,
}

#[derive(Debug, Subcommand)]
enum GuildCommand {
    /// Adopt a guild from an owner-produced bundle.
    Create {
        #[arg(long)]
        bundle: PathBuf,
        /// The head you trust from the owner. Required: a fresh server cannot
        /// otherwise tell an old bundle from the current one.
        #[arg(long)]
        expect_head: String,
    },
    /// Sign a bundle's head with the founder's key.
    Seal {
        #[arg(long)]
        bundle: PathBuf,
        /// Path to the founder's identity seed.
        #[arg(long)]
        founder_key: PathBuf,
    },
    /// Import or migrate a guild from a bundle.
    Import {
        #[arg(long)]
        guild: String,
        #[arg(long)]
        bundle: PathBuf,
        #[arg(long)]
        from: Option<String>,
        /// The head you trust from another member. Required: a fresh server
        /// cannot tell an old signed bundle from the current one.
        #[arg(long)]
        expect_head: Option<String>,
    },
    /// Print a bundle's founder-signed head, for `--expect-head`.
    Head {
        #[arg(long)]
        bundle: PathBuf,
    },
    /// List the guild directories the host would start.
    List,
}

#[derive(Debug, Subcommand)]
enum IdentityCommand {
    /// Print the author id and transport peer id.
    Show,
}

#[tokio::main]
async fn main() {
    if let Err(error) = run().await {
        eprintln!("error: {error:#}");
        std::process::exit(1);
    }
}

async fn run() -> Result<()> {
    let Cli { global, command } = Cli::parse();
    match command {
        Command::Serve(args) => serve(&global, args).await,
        Command::Identity {
            command: IdentityCommand::Show,
        } => identity_show(&global),
        Command::Guild { command } => guild_command(&global, command),
    }
}

async fn serve(global: &Global, args: ServeArgs) -> Result<()> {
    let config = match &global.config {
        Some(path) => ServerConfig::load(path)?,
        None => ServerConfig::default_for(resolve_data_dir(global)?),
    };
    let data_dir = global
        .data_dir
        .clone()
        .unwrap_or_else(|| config.data_dir.clone());
    create_private_dir(&data_dir)?;

    let identity_path = global
        .identity
        .clone()
        .unwrap_or_else(|| data_dir.join("server-identity.key"));
    let (identity, created) = Identity::load_or_create(&identity_path)?;
    if created {
        println!("created server identity: {}", identity_path.display());
    }

    let relay_listen = if args.listen.is_empty() {
        config.relay_listen.clone()
    } else {
        args.listen.clone()
    };

    let host = if args.relay_only {
        None
    } else {
        let mut host = Host::open(data_dir.clone(), identity.clone())?;
        print_host_warnings(&host);
        host.start_all(&config.guilds).await?;
        let peer_id = ovvc_net::transport_identity(identity.seed())?.1;
        for status in host.guilds() {
            for address in &status.listening {
                println!("listening: {address}/p2p/{peer_id}");
            }
        }
        print_scope_note();
        Some(host)
    };

    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let mut relay = if args.relay_only || config.relay {
        Some(tokio::spawn(run_relay(
            identity.seed(),
            relay_listen,
            shutdown_rx,
        )))
    } else {
        None
    };

    if args.relay_only {
        println!("relay-only mode: guild nodes are not started");
    }

    let relay_outcome: Result<()> = match relay.as_mut() {
        Some(task) => {
            let mut outcome: Result<()> = Ok(());
            let finished_first = tokio::select! {
                _ = wait_for_shutdown() => {
                    let _ = shutdown_tx.send(true);
                    false
                }
                result = &mut *task => {
                    outcome = flatten_join(result);
                    true
                }
            };
            if !finished_first {
                outcome = flatten_join(task.await);
            }
            outcome
        }
        None => {
            wait_for_shutdown().await;
            println!("shutting down");
            Ok(())
        }
    };

    if let Some(host) = host {
        host.shutdown().await;
    }
    relay_outcome
}

fn flatten_join(result: Result<anyhow::Result<()>, tokio::task::JoinError>) -> Result<()> {
    match result {
        Ok(inner) => inner,
        Err(join) => Err(anyhow::anyhow!("relay task: {join}")),
    }
}

fn identity_show(global: &Global) -> Result<()> {
    let identity = load_identity(global)?;
    let (_, peer) = ovvc_net::transport_identity(identity.seed())?;
    println!("author: {}", identity.author_id());
    println!("peer: {peer}");
    Ok(())
}

fn guild_command(global: &Global, command: GuildCommand) -> Result<()> {
    match command {
        GuildCommand::Head { bundle } => {
            let manifest = read_manifest(&bundle)?;
            let signed = manifest.signed_head()?;
            println!("guild: {}", manifest.guild);
            println!("head: {}", signed.event);
            println!("events: {}", signed.event_count);
            println!("lamport: {}", signed.lamport);
            Ok(())
        }
        GuildCommand::List => {
            let identity = load_identity(global)?;
            let host = Host::open(resolve_data_dir(global)?, identity)?;
            print_host_warnings(&host);
            for status in host.guilds() {
                println!(
                    "{}  {}  listening={}  connected={}",
                    status.id,
                    status.name,
                    status.listening.len(),
                    status.connected
                );
            }
            print_scope_note();
            Ok(())
        }
        GuildCommand::Create {
            bundle,
            expect_head,
        } => {
            let expected_head = parse_event_id(&expect_head)?;
            let identity = load_identity(global)?;
            let report = import_bundle_with(
                &bundle,
                &resolve_data_dir(global)?,
                identity.author_id(),
                None,
                Some(expected_head),
            )?;
            print_report(&report);
            Ok(())
        }
        GuildCommand::Seal {
            bundle,
            founder_key,
        } => {
            let founder = Identity::load(&founder_key)?;
            seal_bundle(&bundle, &founder)?;
            println!("sealed {}", bundle.display());
            Ok(())
        }
        GuildCommand::Import {
            guild,
            bundle,
            from,
            expect_head,
        } => {
            if let Some(peer) = from {
                bail!(
                    "live fetch from {peer} for guild {guild} is not implemented yet; use --bundle"
                );
            }
            let Some(expect_head) = expect_head else {
                bail!(
                    "--expect-head is required: pass the head you trust from the owner \
                     or another member, so an old bundle cannot be imported as current"
                );
            };
            let expected = parse_guild_id(&guild)?;
            let expected_head = parse_event_id(&expect_head)?;
            let identity = load_identity(global)?;
            let report = import_bundle_with(
                &bundle,
                &resolve_data_dir(global)?,
                identity.author_id(),
                Some(expected),
                Some(expected_head),
            )?;
            print_report(&report);
            Ok(())
        }
    }
}

fn parse_guild_id(value: &str) -> Result<GuildId> {
    let bytes = hex::decode(value).context("invalid guild id")?;
    GuildId::from_slice(&bytes).context("invalid guild id")
}

fn parse_event_id(value: &str) -> Result<EventId> {
    let bytes = hex::decode(value).context("invalid event id")?;
    EventId::from_slice(&bytes).context("invalid event id")
}

fn print_host_warnings(host: &Host) {
    for warning in host.warnings() {
        eprintln!(
            "warning: skipped guild directory {}: {}",
            warning.dir.display(),
            warning.reason
        );
    }
}

fn print_scope_note() {
    println!(
        "note: the server hosts the guild log and validates signatures and the roster; \
         member admission and role changes remain owner operations"
    );
}

fn print_report(report: &ImportReport) {
    let parity = if report.parity_checked {
        "parity checked"
    } else {
        "not present"
    };
    println!(
        "hosted {} ({} events, {parity})",
        report.guild, report.events
    );
}

fn load_identity(global: &Global) -> Result<Identity> {
    let path = identity_path(global)?;
    let (identity, created) = Identity::load_or_create(&path)?;
    if created {
        println!("created server identity: {}", path.display());
    }
    Ok(identity)
}

fn resolve_data_dir(global: &Global) -> Result<PathBuf> {
    if let Some(dir) = &global.data_dir {
        return Ok(dir.clone());
    }
    if let Some(path) = &global.config {
        return Ok(ServerConfig::load(path)?.data_dir);
    }
    // An explicit identity path names its own data root, which keeps a
    // test or portable install from touching the platform data directory.
    if let Some(path) = &global.identity
        && let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        return Ok(parent.to_path_buf());
    }
    let dirs = ProjectDirs::from("org", "ovvc", "ovvc")
        .context("could not determine a data directory; pass --data-dir")?;
    Ok(dirs.data_dir().to_path_buf())
}

fn identity_path(global: &Global) -> Result<PathBuf> {
    let path = match &global.identity {
        Some(path) => path.clone(),
        None => resolve_data_dir(global)?.join("server-identity.key"),
    };
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    Ok(path)
}

async fn wait_for_shutdown() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        let mut term = signal(SignalKind::terminate()).expect("install SIGTERM handler");
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = term.recv() => {}
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}
