use crate::identity::IdentityState;
use serde::{Deserialize, Serialize};
use socket2::{Domain, Protocol, Socket, Type};
use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, SocketAddrV4};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter, Manager};
use tokio::net::UdpSocket;
use tokio::sync::Mutex;
use uuid::Uuid;

/// Deliberately different from LocalSend's default (53317) so a real
/// LocalSend instance on the same LAN isn't confused for a gklsan_wifi_transfer peer.
pub const DISCOVERY_PORT: u16 = 58211;
const BEACON_INTERVAL: Duration = Duration::from_secs(3);
const PEER_TIMEOUT: Duration = Duration::from_secs(10);
const PRUNE_INTERVAL: Duration = Duration::from_secs(2);

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Beacon {
    app: String,
    protocol_version: u8,
    device_id: Uuid,
    device_name: String,
    platform: String,
    tcp_port: u16,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PeerInfo {
    pub device_id: Uuid,
    pub device_name: String,
    pub platform: String,
    pub addr: IpAddr,
    pub tcp_port: u16,
    #[serde(skip)]
    pub last_seen: Instant,
}

#[derive(Default)]
pub struct PeerTable(pub Mutex<HashMap<Uuid, PeerInfo>>);

/// Binds with SO_REUSEADDR/SO_REUSEPORT so multiple local instances (used for
/// same-machine testing) can all receive broadcasts on the same port, and
/// enables SO_BROADCAST for sending.
fn make_socket() -> std::io::Result<std::net::UdpSocket> {
    let socket = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
    socket.set_reuse_address(true)?;
    #[cfg(unix)]
    socket.set_reuse_port(true)?;
    socket.set_broadcast(true)?;
    socket.set_nonblocking(true)?;
    let addr: SocketAddr = SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, DISCOVERY_PORT).into();
    socket.bind(&addr.into())?;
    Ok(socket.into())
}

/// Subnet-directed broadcast addresses (ip | ~netmask) per non-loopback
/// interface, plus the global 255.255.255.255 as a fallback. More reliable
/// than the global broadcast alone, especially on Android.
fn broadcast_addresses() -> Vec<Ipv4Addr> {
    let mut addrs = vec![Ipv4Addr::new(255, 255, 255, 255)];
    if let Ok(ifaces) = if_addrs::get_if_addrs() {
        for iface in ifaces {
            if iface.is_loopback() {
                continue;
            }
            if let if_addrs::IfAddr::V4(v4) = iface.addr {
                if let Some(broadcast) = v4.broadcast {
                    addrs.push(broadcast);
                }
            }
        }
    }
    addrs
}

pub fn spawn(app: AppHandle, tcp_port: u16) {
    let std_socket = match make_socket() {
        Ok(s) => s,
        Err(e) => {
            eprintln!("discovery socket error: {e}");
            return;
        }
    };
    let socket = match UdpSocket::from_std(std_socket) {
        Ok(s) => Arc::new(s),
        Err(e) => {
            eprintln!("discovery socket error: {e}");
            return;
        }
    };

    let beacon_socket = socket.clone();
    let beacon_app = app.clone();
    tauri::async_runtime::spawn(async move {
        beacon_loop(beacon_app, beacon_socket, tcp_port).await;
    });

    let listen_app = app.clone();
    tauri::async_runtime::spawn(async move {
        listen_loop(listen_app, socket).await;
    });

    tauri::async_runtime::spawn(async move {
        prune_loop(app).await;
    });
}

async fn beacon_loop(app: AppHandle, socket: Arc<UdpSocket>, tcp_port: u16) {
    let device_id = {
        let state = app.state::<IdentityState>();
        let guard = state.0.lock().unwrap();
        guard.device_id
    };
    let platform = std::env::consts::OS.to_string();

    loop {
        let device_name = {
            let state = app.state::<IdentityState>();
            let guard = state.0.lock().unwrap();
            guard.device_name.clone()
        };
        let beacon = Beacon {
            app: "gklsan_wifi_transfer".to_string(),
            protocol_version: 1,
            device_id,
            device_name,
            platform: platform.clone(),
            tcp_port,
        };
        if let Ok(payload) = serde_json::to_vec(&beacon) {
            for addr in broadcast_addresses() {
                let target = SocketAddrV4::new(addr, DISCOVERY_PORT);
                let _ = socket.send_to(&payload, target).await;
            }
        }
        tokio::time::sleep(BEACON_INTERVAL).await;
    }
}

async fn listen_loop(app: AppHandle, socket: Arc<UdpSocket>) {
    let my_id = {
        let state = app.state::<IdentityState>();
        let guard = state.0.lock().unwrap();
        guard.device_id
    };
    let mut buf = [0u8; 2048];
    loop {
        let (len, addr) = match socket.recv_from(&mut buf).await {
            Ok(v) => v,
            Err(_) => continue,
        };
        let Ok(beacon) = serde_json::from_slice::<Beacon>(&buf[..len]) else {
            continue;
        };
        if beacon.app != "gklsan_wifi_transfer" || beacon.device_id == my_id {
            continue;
        }
        let peer = PeerInfo {
            device_id: beacon.device_id,
            device_name: beacon.device_name,
            platform: beacon.platform,
            addr: addr.ip(),
            tcp_port: beacon.tcp_port,
            last_seen: Instant::now(),
        };
        {
            let table = app.state::<PeerTable>();
            table.0.lock().await.insert(peer.device_id, peer);
        }
        emit_peers(&app).await;
    }
}

async fn prune_loop(app: AppHandle) {
    loop {
        tokio::time::sleep(PRUNE_INTERVAL).await;
        let changed = {
            let table = app.state::<PeerTable>();
            let mut map = table.0.lock().await;
            let before = map.len();
            map.retain(|_, p| p.last_seen.elapsed() < PEER_TIMEOUT);
            map.len() != before
        };
        if changed {
            emit_peers(&app).await;
        }
    }
}

async fn emit_peers(app: &AppHandle) {
    let peers: Vec<PeerInfo> = {
        let table = app.state::<PeerTable>();
        let map = table.0.lock().await;
        map.values().cloned().collect()
    };
    let _ = app.emit("peers-updated", peers);
}
