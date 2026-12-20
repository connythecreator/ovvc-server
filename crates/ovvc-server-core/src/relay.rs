// The generated `NetworkBehaviour` dispatch trips `unreachable_code` on recent
// compilers; the warning points into the derive expansion, not at this code.
#![allow(unreachable_code)]

use std::collections::HashMap;
use std::net::IpAddr;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use futures::StreamExt;
use libp2p::multiaddr::Protocol;
use libp2p::swarm::{ConnectionId, NetworkBehaviour, SwarmEvent};
use libp2p::{Multiaddr, PeerId, Swarm, SwarmBuilder, identify, noise, ping, relay, tcp, yamux};
use tokio::sync::watch;

#[derive(NetworkBehaviour)]
struct ServerBehaviour {
    relay: relay::Behaviour,
    identify: identify::Behaviour,
    ping: ping::Behaviour,
}

/// The relay's reservation and circuit pools.
///
/// libp2p's default allows four reservations per peer, so a single host with
/// 32 transport keys can take the whole 128-slot pool and deny every other
/// guild. One reservation is enough for one peer, and two leave room for a
/// reconnect replacing the old reservation.
#[derive(Debug, Clone, Copy)]
pub struct RelayLimits {
    pub max_reservations: usize,
    pub max_reservations_per_peer: usize,
    pub max_circuits: usize,
    pub max_circuits_per_peer: usize,
    /// Concurrent transport connections accepted from one IP address.
    pub max_connections_per_ip: usize,
}

impl Default for RelayLimits {
    fn default() -> Self {
        Self {
            max_reservations: 128,
            max_reservations_per_peer: 2,
            max_circuits: 64,
            max_circuits_per_peer: 4,
            max_connections_per_ip: 8,
        }
    }
}

fn relay_config(limits: &RelayLimits) -> relay::Config {
    relay::Config {
        max_reservations: limits.max_reservations,
        max_reservations_per_peer: limits.max_reservations_per_peer,
        max_circuits: limits.max_circuits,
        max_circuits_per_peer: limits.max_circuits_per_peer,
        ..relay::Config::default()
    }
}

/// Run the relay until `shutdown` flips to true.
///
/// The relay and every guild node derive their transport identity from the
/// same ed25519 seed, so the peer id a client pins at the relay is the same
/// id it sees for the guild.
pub async fn run_relay(
    identity_seed: [u8; 32],
    listen: Vec<String>,
    shutdown: watch::Receiver<bool>,
) -> Result<()> {
    run_relay_with(identity_seed, listen, shutdown, RelayLimits::default()).await
}

pub async fn run_relay_with(
    identity_seed: [u8; 32],
    listen: Vec<String>,
    mut shutdown: watch::Receiver<bool>,
    limits: RelayLimits,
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
                relay: relay::Behaviour::new(key.public().to_peer_id(), relay_config(&limits)),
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

    let mut limiter = IpLimiter::new(limits.max_connections_per_ip);
    loop {
        tokio::select! {
            _ = shutdown.changed() => break,
            event = swarm.select_next_some() => {
                handle_event(&mut swarm, event, peer_id, &mut limiter);
            }
        }
    }
    println!("shutting down");
    Ok(())
}

/// A concurrent connection cap keyed by the peer's IP address.
///
/// libp2p's connection limits are per peer id, and a host can mint as many
/// transport keys as it likes. Counting connections per source IP makes one
/// host occupy a bounded share of the relay's sockets.
struct IpLimiter {
    max_per_ip: usize,
    active: HashMap<IpAddr, usize>,
    connections: HashMap<ConnectionId, IpAddr>,
    /// Last refusal logged per IP, so a connection loop cannot fill the log.
    last_refusal_log: HashMap<IpAddr, Instant>,
}

impl IpLimiter {
    fn new(max_per_ip: usize) -> Self {
        Self {
            max_per_ip: max_per_ip.max(1),
            active: HashMap::new(),
            connections: HashMap::new(),
            last_refusal_log: HashMap::new(),
        }
    }

    /// Account for a new incoming connection. `Some(ip)` means it must be
    /// closed; the caller logs that through [`Self::should_log_refusal`].
    fn admit(&mut self, id: ConnectionId, remote: &Multiaddr) -> Option<IpAddr> {
        let ip = ip_of(remote)?;
        let count = self.active.entry(ip).or_default();
        if *count >= self.max_per_ip {
            return Some(ip);
        }
        *count += 1;
        self.connections.insert(id, ip);
        None
    }

    /// True at most once a minute per refused IP.
    fn should_log_refusal(&mut self, ip: IpAddr) -> bool {
        const INTERVAL: Duration = Duration::from_secs(60);
        let now = Instant::now();
        match self.last_refusal_log.get(&ip) {
            Some(last) if now.duration_since(*last) < INTERVAL => false,
            _ => {
                self.last_refusal_log.insert(ip, now);
                true
            }
        }
    }

    fn release(&mut self, id: ConnectionId) {
        let Some(ip) = self.connections.remove(&id) else {
            return;
        };
        if let Some(count) = self.active.get_mut(&ip) {
            *count = count.saturating_sub(1);
            if *count == 0 {
                self.active.remove(&ip);
            }
        }
    }
}

fn ip_of(address: &Multiaddr) -> Option<IpAddr> {
    address.iter().find_map(|protocol| match protocol {
        Protocol::Ip4(ip) => Some(IpAddr::V4(ip)),
        Protocol::Ip6(ip) => Some(IpAddr::V6(ip)),
        _ => None,
    })
}

fn handle_event(
    swarm: &mut Swarm<ServerBehaviour>,
    event: SwarmEvent<ServerBehaviourEvent>,
    peer_id: PeerId,
    limiter: &mut IpLimiter,
) {
    match event {
        SwarmEvent::IncomingConnection {
            connection_id,
            send_back_addr,
            ..
        } => {
            if let Some(ip) = limiter.admit(connection_id, &send_back_addr) {
                if limiter.should_log_refusal(ip) {
                    eprintln!(
                        "refused incoming connection from {send_back_addr}: \
                         per-IP connection limit reached"
                    );
                }
                let _ = swarm.close_connection(connection_id);
            }
        }
        SwarmEvent::IncomingConnectionError {
            connection_id,
            error,
            ..
        } => {
            limiter.release(connection_id);
            eprintln!("incoming connection error: {error:?}");
        }
        SwarmEvent::NewListenAddr { address, .. } => {
            println!("listening: {address}/p2p/{peer_id}");
        }
        SwarmEvent::ConnectionEstablished { peer_id: peer, .. } => {
            println!("connected: {peer}");
        }
        SwarmEvent::ConnectionClosed {
            peer_id: peer,
            connection_id,
            ..
        } => {
            limiter.release(connection_id);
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
        _ => {}
    }
}

#[cfg(test)]
mod relay_limit_tests {
    use super::*;

    #[test]
    fn the_pool_limits_are_tightened() {
        let limits = RelayLimits::default();
        let config = relay_config(&limits);
        assert_eq!(config.max_reservations, 128);
        assert_eq!(config.max_reservations_per_peer, 2);
        assert_eq!(config.max_circuits, 64);
        assert_eq!(config.max_circuits_per_peer, 4);
        // One host can no longer take the whole pool with 32 keys.
        assert!(
            config.max_reservations / config.max_reservations_per_peer > 32,
            "a single host must not be able to fill the reservation pool"
        );
    }

    #[test]
    fn a_single_ip_cannot_hold_more_than_the_connection_cap() {
        let mut limiter = IpLimiter::new(2);
        let first: Multiaddr = "/ip4/10.0.0.7/tcp/1".parse().unwrap();
        let second: Multiaddr = "/ip4/10.0.0.7/tcp/2".parse().unwrap();
        let other: Multiaddr = "/ip4/10.0.0.8/tcp/3".parse().unwrap();

        assert!(
            limiter
                .admit(ConnectionId::new_unchecked(1), &first)
                .is_none()
        );
        assert!(
            limiter
                .admit(ConnectionId::new_unchecked(2), &second)
                .is_none()
        );
        assert!(
            limiter
                .admit(ConnectionId::new_unchecked(3), &first)
                .is_some()
        );
        assert!(
            limiter
                .admit(ConnectionId::new_unchecked(4), &other)
                .is_none()
        );

        limiter.release(ConnectionId::new_unchecked(1));
        assert!(
            limiter
                .admit(ConnectionId::new_unchecked(5), &first)
                .is_none()
        );
        // Releasing an unknown id does not free a live slot.
        limiter.release(ConnectionId::new_unchecked(99));
        assert!(
            limiter
                .admit(ConnectionId::new_unchecked(6), &first)
                .is_some()
        );
    }

    #[test]
    fn an_address_without_an_ip_is_not_capped() {
        let mut limiter = IpLimiter::new(1);
        let dns: Multiaddr = "/dns4/example.com/tcp/1".parse().unwrap();
        assert!(
            limiter
                .admit(ConnectionId::new_unchecked(1), &dns)
                .is_none()
        );
        assert!(
            limiter
                .admit(ConnectionId::new_unchecked(2), &dns)
                .is_none()
        );
    }
}
