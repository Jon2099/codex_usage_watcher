mod interfaces;
mod protocol;

use std::{
    collections::{HashMap, VecDeque},
    io::ErrorKind,
    net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket},
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, Result};
use chrono::Utc;
use crossbeam_channel::{Receiver, Sender, TryRecvError, unbounded};
use tracing::{debug, info, warn};

use crate::{
    config::UdpConfig,
    domain::{ConnectionState, QuotaState},
};
use interfaces::{PhysicalInterface, enumerate_physical_ipv4};
use protocol::{
    Crypto, KIND_NO_SNAPSHOT, KIND_REQUEST, KIND_SNAPSHOT, MAX_PACKET_LEN, NoSnapshotPayload,
    QuotaPayload, RequestPayload, SnapshotPayload,
};

const UDP_PORT: u16 = 39_393;
const HEARTBEAT_INTERVAL: Duration = Duration::from_secs(60);
const INTERFACE_REFRESH_INTERVAL: Duration = Duration::from_secs(30);
const PER_SOURCE_RESPONSE_INTERVAL: Duration = Duration::from_secs(2);
const GLOBAL_RESPONSE_LIMIT: usize = 10;

enum Command {
    Publish(QuotaState),
    Shutdown,
}

pub struct UdpHandle {
    commands: Sender<Command>,
}

impl UdpHandle {
    pub fn publish(&self, state: QuotaState) {
        let _ = self.commands.send(Command::Publish(state));
    }

    pub fn shutdown(&self) {
        let _ = self.commands.send(Command::Shutdown);
    }
}

impl Drop for UdpHandle {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct CachedQuota {
    h5_remaining_tenths: u16,
    h5_reset: i64,
    week_remaining_tenths: u16,
    week_reset: i64,
    stale: bool,
}

impl CachedQuota {
    fn from_state(state: &QuotaState) -> Option<Self> {
        let primary = state.snapshot.primary.as_ref()?;
        let secondary = state.snapshot.secondary.as_ref()?;
        let updated_at = state.updated_at?;
        Some(Self {
            h5_remaining_tenths: percent_tenths(primary.remaining_percent()),
            h5_reset: primary.resets_at?,
            week_remaining_tenths: percent_tenths(secondary.remaining_percent()),
            week_reset: secondary.resets_at?,
            stale: !matches!(state.connection, ConnectionState::Live)
                || (Utc::now() - updated_at).num_seconds() > 90,
        })
    }

    fn payload(&self, sid: u32, seq: u64, reply: Option<u64>) -> SnapshotPayload {
        SnapshotPayload {
            sid,
            seq,
            reply,
            sent: Utc::now().timestamp(),
            stale: self.stale,
            h5: QuotaPayload {
                remain: self.h5_remaining_tenths as f32 / 10.0,
                reset: self.h5_reset,
            },
            week: QuotaPayload {
                remain: self.week_remaining_tenths as f32 / 10.0,
                reset: self.week_reset,
            },
        }
    }
}

pub fn spawn(config: &UdpConfig) -> Result<Option<UdpHandle>> {
    if !config.enabled {
        return Ok(None);
    }

    let crypto = Crypto::from_app_key(&config.app_key)?;
    let listener = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, UDP_PORT)).with_context(|| {
        format!("failed to listen for UDP snapshot requests on port {UDP_PORT}")
    })?;
    listener.set_nonblocking(true)?;
    let (command_tx, command_rx) = unbounded();
    let key_id = crypto.key_id_hex();
    thread::Builder::new()
        .name("quota-udp".into())
        .spawn(move || run_service(listener, crypto, command_rx))
        .context("failed to start UDP service thread")?;
    info!(port = UDP_PORT, %key_id, "encrypted UDP quota service enabled");
    Ok(Some(UdpHandle {
        commands: command_tx,
    }))
}

fn run_service(listener: UdpSocket, crypto: Crypto, commands: Receiver<Command>) {
    let mut sid_bytes = [0_u8; 4];
    if let Err(error) = getrandom::fill(&mut sid_bytes) {
        warn!(%error, "cannot initialize UDP session id");
        return;
    }
    let sid = u32::from_be_bytes(sid_bytes);
    let mut sequence = 0_u64;
    let mut cache: Option<CachedQuota> = None;
    let mut last_broadcast: Option<Instant> = None;
    let mut interfaces = refresh_interfaces();
    let mut interfaces_updated = Instant::now();
    let mut seen_requests: HashMap<(IpAddr, u32), u64> = HashMap::new();
    let mut source_limits: HashMap<IpAddr, Instant> = HashMap::new();
    let mut global_responses = VecDeque::new();
    let mut buffer = [0_u8; MAX_PACKET_LEN + 1];

    loop {
        let mut should_stop = false;
        let mut channel_disconnected = false;
        loop {
            match commands.try_recv() {
                Ok(Command::Publish(state)) => {
                    if let Some(next) = CachedQuota::from_state(&state) {
                        let changed = cache.as_ref() != Some(&next);
                        cache = Some(next);
                        if changed {
                            sequence = sequence.wrapping_add(1);
                            if let Some(snapshot) = cache.as_ref() {
                                broadcast_snapshot(&crypto, snapshot, sid, sequence, &interfaces);
                                last_broadcast = Some(Instant::now());
                            }
                        }
                    }
                }
                Ok(Command::Shutdown) => should_stop = true,
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    channel_disconnected = true;
                    break;
                }
            }
        }
        if should_stop || channel_disconnected {
            return;
        }

        if interfaces_updated.elapsed() >= INTERFACE_REFRESH_INTERVAL {
            interfaces = refresh_interfaces();
            interfaces_updated = Instant::now();
        }

        if cache.is_some() && last_broadcast.is_none_or(|last| last.elapsed() >= HEARTBEAT_INTERVAL)
        {
            sequence = sequence.wrapping_add(1);
            if let Some(snapshot) = cache.as_ref() {
                broadcast_snapshot(&crypto, snapshot, sid, sequence, &interfaces);
                last_broadcast = Some(Instant::now());
            }
        }

        loop {
            match listener.recv_from(&mut buffer) {
                Ok((length, source)) if length <= MAX_PACKET_LEN => {
                    let Some(interface) = matching_interface(source, &interfaces) else {
                        debug!(%source, "ignored UDP request outside physical LAN subnets");
                        continue;
                    };
                    let Ok(packet) = crypto.decode(&buffer[..length]) else {
                        continue;
                    };
                    if packet.kind != KIND_REQUEST {
                        continue;
                    }
                    let Ok(request) = packet.payload::<RequestPayload>() else {
                        continue;
                    };
                    if !accept_request(
                        source,
                        &request,
                        &mut seen_requests,
                        &mut source_limits,
                        &mut global_responses,
                    ) {
                        continue;
                    }

                    sequence = sequence.wrapping_add(1);
                    let response = if let Some(snapshot) = cache.as_ref() {
                        crypto.encode(
                            KIND_SNAPSHOT,
                            &snapshot.payload(sid, sequence, Some(request.rid)),
                        )
                    } else {
                        crypto.encode(
                            KIND_NO_SNAPSHOT,
                            &NoSnapshotPayload {
                                reply: request.rid,
                                retry_after: 5,
                            },
                        )
                    };
                    match response.and_then(|packet| send_unicast(interface, source, &packet)) {
                        Ok(()) => {
                            debug!(%source, rid = request.rid, "answered UDP snapshot request")
                        }
                        Err(error) => {
                            warn!(%error, %source, "failed to answer UDP snapshot request")
                        }
                    }
                }
                Ok(_) => {}
                Err(error) if error.kind() == ErrorKind::WouldBlock => break,
                Err(error) => {
                    warn!(%error, "UDP request receive failed");
                    break;
                }
            }
        }
        thread::sleep(Duration::from_millis(50));
    }
}

fn refresh_interfaces() -> Vec<PhysicalInterface> {
    match enumerate_physical_ipv4() {
        Ok(interfaces) => {
            for interface in &interfaces {
                debug!(
                    name = %interface.name,
                    index = interface.index,
                    address = %interface.address,
                    broadcast = %interface.broadcast,
                    "eligible physical UDP interface"
                );
            }
            interfaces
        }
        Err(error) => {
            warn!(%error, "physical network interface enumeration failed");
            Vec::new()
        }
    }
}

fn broadcast_snapshot(
    crypto: &Crypto,
    snapshot: &CachedQuota,
    sid: u32,
    sequence: u64,
    interfaces: &[PhysicalInterface],
) {
    let packet = match crypto.encode(KIND_SNAPSHOT, &snapshot.payload(sid, sequence, None)) {
        Ok(packet) => packet,
        Err(error) => {
            warn!(%error, "failed to encode UDP quota snapshot");
            return;
        }
    };
    for interface in interfaces {
        match send_broadcast(interface, &packet) {
            Ok(()) => debug!(
                interface = %interface.name,
                target = %interface.broadcast,
                bytes = packet.len(),
                sequence,
                "broadcast UDP quota snapshot"
            ),
            Err(error) => warn!(
                %error,
                interface = %interface.name,
                "UDP quota broadcast failed"
            ),
        }
    }
}

fn matching_interface(
    source: SocketAddr,
    interfaces: &[PhysicalInterface],
) -> Option<&PhysicalInterface> {
    let IpAddr::V4(source_ip) = source.ip() else {
        return None;
    };
    interfaces
        .iter()
        .find(|interface| interface.contains(source_ip))
}

fn accept_request(
    source: SocketAddr,
    request: &RequestPayload,
    seen: &mut HashMap<(IpAddr, u32), u64>,
    sources: &mut HashMap<IpAddr, Instant>,
    global: &mut VecDeque<Instant>,
) -> bool {
    let key = (source.ip(), request.sid);
    if seen
        .get(&key)
        .is_some_and(|sequence| request.seq <= *sequence)
    {
        return false;
    }
    let now = Instant::now();
    if sources
        .get(&source.ip())
        .is_some_and(|last| now.duration_since(*last) < PER_SOURCE_RESPONSE_INTERVAL)
    {
        return false;
    }
    while global
        .front()
        .is_some_and(|time| now.duration_since(*time) >= Duration::from_secs(1))
    {
        global.pop_front();
    }
    if global.len() >= GLOBAL_RESPONSE_LIMIT {
        return false;
    }
    seen.insert(key, request.seq);
    sources.insert(source.ip(), now);
    global.push_back(now);
    true
}

fn send_broadcast(interface: &PhysicalInterface, packet: &[u8]) -> Result<()> {
    let socket = UdpSocket::bind((interface.address, 0))?;
    socket.set_broadcast(true)?;
    socket
        .send_to(packet, (interface.broadcast, UDP_PORT))
        .map(|_| ())
        .map_err(Into::into)
}

fn send_unicast(interface: &PhysicalInterface, target: SocketAddr, packet: &[u8]) -> Result<()> {
    let socket = UdpSocket::bind((interface.address, 0))?;
    socket.send_to(packet, target)?;
    Ok(())
}

fn percent_tenths(percent: f32) -> u16 {
    (percent.clamp(0.0, 100.0) * 10.0).round() as u16
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::{RateLimitSnapshot, RateLimitWindow};

    #[test]
    fn normalizes_only_complete_snapshots() {
        let mut state = QuotaState::default();
        assert!(CachedQuota::from_state(&state).is_none());
        state.snapshot = RateLimitSnapshot {
            primary: Some(RateLimitWindow {
                used_percent: 66.04,
                resets_at: Some(100),
                ..Default::default()
            }),
            secondary: Some(RateLimitWindow {
                used_percent: 10.0,
                resets_at: Some(200),
                ..Default::default()
            }),
            ..Default::default()
        };
        state.connection = ConnectionState::Live;
        state.updated_at = Some(Utc::now());
        let cached = CachedQuota::from_state(&state).unwrap();
        assert_eq!(cached.h5_remaining_tenths, 340);
        assert_eq!(cached.week_remaining_tenths, 900);
        assert!(!cached.stale);
    }

    #[test]
    fn rejects_replayed_request_sequence() {
        let source = "192.168.1.5:39393".parse().unwrap();
        let request = RequestPayload {
            sid: 7,
            seq: 1,
            rid: 9,
            sent: 0,
        };
        let mut seen = HashMap::new();
        let mut sources = HashMap::new();
        let mut global = VecDeque::new();
        assert!(accept_request(
            source,
            &request,
            &mut seen,
            &mut sources,
            &mut global
        ));
        assert!(!accept_request(
            source,
            &request,
            &mut seen,
            &mut sources,
            &mut global
        ));
    }
}
