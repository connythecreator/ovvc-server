// The generated `NetworkBehaviour` dispatch trips `unreachable_code` on recent
// compilers; the warning points into the derive expansion, not at this code.
#![allow(unreachable_code)]

use std::time::Duration;

use anyhow::{Context, Result};
use futures::StreamExt;
use libp2p::swarm::{NetworkBehaviour, SwarmEvent};
use libp2p::{Multiaddr, PeerId, SwarmBuilder, identify, noise, ping, relay, tcp, yamux};
use tokio::sync::watch;

#[derive(NetworkBehaviour)]
struct ServerBehaviour {
    relay: relay::Behaviour,
    identify: identify::Behaviour,
    ping: ping::Behaviour,
}

/// Run the relay until `shutdown` flips to true.
///
/// The relay and every guild node derive their transport identity from the
/// same ed25519 seed, so the peer id a client pins at the relay is the same
/// id it sees for the guild.
pub async fn run_relay(
    identity_seed: [u8; 32],
    listen: Vec<String>,
    mut shutdown: watch::Receiver<bool>,
) -> Result<()> {
    let (keypair, peer_id) = ovvc_net::transport_identity(identity_seed)?;

    let mut swarm = SwarmBuilder::with_existing_identity(keypair)
        .with_tokio()
        .with_tcp(
            tcp::Config::default(),
            noise::Config::new,
            yamux::Config::default,
        )?
        .with_behaviour(|key| {
            Ok(ServerBehaviour {
                relay: relay::Behaviour::new(key.public().to_peer_id(), relay::Config::default()),
                identify: identify::Behaviour::new(identify::Config::new(
                    ovvc_net::IDENTIFY_PROTOCOL.to_string(),
                    key.public(),
                )),
                ping: ping::Behaviour::new(ping::Config::new()),
            })
        })?
        .with_swarm_config(|cfg| cfg.with_idle_connection_timeout(Duration::from_secs(300)))
        .build();

    for address in &listen {
        let address: Multiaddr = address
            .parse()
            .with_context(|| format!("invalid listen multiaddr: {address}"))?;
        swarm
            .listen_on(address.clone())
            .with_context(|| format!("listening on {address}"))?;
    }

    println!("relay peer id: {peer_id}");
    println!("share this with clients: <listen-address>/p2p/{peer_id}");

    loop {
        tokio::select! {
            _ = shutdown.changed() => break,
            event = swarm.select_next_some() => {
                handle_event(event, peer_id);
            }
        }
    }
    println!("shutting down");
    Ok(())
}

fn handle_event(event: SwarmEvent<ServerBehaviourEvent>, peer_id: PeerId) {
    match event {
        SwarmEvent::NewListenAddr { address, .. } => {
            println!("listening: {address}/p2p/{peer_id}");
        }
        SwarmEvent::ConnectionEstablished { peer_id: peer, .. } => {
            println!("connected: {peer}");
        }
        SwarmEvent::ConnectionClosed { peer_id: peer, .. } => {
            println!("disconnected: {peer}");
        }
        SwarmEvent::Behaviour(ServerBehaviourEvent::Relay(event)) => match event {
            relay::Event::ReservationReqAccepted {
                src_peer_id,
                renewed,
            } => {
                let action = if renewed { "renewed" } else { "accepted" };
                println!("reservation {action}: {src_peer_id}");
            }
            relay::Event::ReservationClosed { src_peer_id } => {
                println!("reservation closed: {src_peer_id}");
            }
            relay::Event::CircuitReqAccepted {
                src_peer_id,
                dst_peer_id,
            } => {
                println!("circuit: {src_peer_id} -> {dst_peer_id}");
            }
            _ => {}
        },
        SwarmEvent::OutgoingConnectionError { error, .. } => {
            eprintln!("outgoing connection error: {error:?}");
        }
        SwarmEvent::IncomingConnectionError { error, .. } => {
            eprintln!("incoming connection error: {error:?}");
        }
        _ => {}
    }
}
