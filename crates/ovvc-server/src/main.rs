use std::path::PathBuf;

use anyhow::{Context, Result};
use clap::Parser;
use directories::ProjectDirs;
use ovvc_core::Identity;
use tokio::sync::watch;

#[derive(Debug, Parser)]
#[command(
    name = "ovvc-server",
    version,
    about = "Optional relay server for ovvc"
)]
struct Cli {
    /// Multiaddr to listen on. Repeatable.
    #[arg(long, default_value = "/ip4/0.0.0.0/tcp/7000")]
    listen: Vec<String>,

    /// Path to the server identity seed.
    #[arg(long)]
    identity: Option<PathBuf>,
}

#[tokio::main]
async fn main() {
    if let Err(error) = run().await {
        eprintln!("error: {error:#}");
        std::process::exit(1);
    }
}

async fn run() -> Result<()> {
    let cli = Cli::parse();
    let identity_path = match cli.identity {
        Some(path) => path,
        None => default_identity_path()?,
    };
    let (identity, created) = Identity::load_or_create(&identity_path)?;

    if created {
        println!("created server identity: {}", identity_path.display());
    }

    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let mut relay = tokio::spawn(ovvc_server_core::run_relay(
        identity.seed(),
        cli.listen,
        shutdown_rx,
    ));

    tokio::select! {
        signal = tokio::signal::ctrl_c() => {
            signal?;
            let _ = shutdown_tx.send(true);
            relay.await??;
        }
        result = &mut relay => {
            result??;
        }
    }
    Ok(())
}

fn default_identity_path() -> Result<PathBuf> {
    let dirs = ProjectDirs::from("org", "ovvc", "ovvc")
        .context("could not determine a data directory; pass --identity")?;
    std::fs::create_dir_all(dirs.data_dir())?;
    Ok(dirs.data_dir().join("server-identity.key"))
}
