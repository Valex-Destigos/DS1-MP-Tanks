//! Non-blocking client UDP transport for input sending and snapshot polling.

use crate::config::net;
use crate::state::ClientState;
use protocol::{InputFrame, Packet};
use std::io;
use std::net::{ToSocketAddrs, UdpSocket};

/// Manages the client's non-blocking UDP socket and input send cadence.
pub struct NetworkClient {
    socket: UdpSocket,
    buf: [u8; net::RECV_BUF_SIZE],
    packet_timer: f32,
    pending_shoot: bool,
}

impl NetworkClient {
    /// Binds an ephemeral UDP socket on any interface and connects it to `server_addr`.
    pub fn connect(server_addr: &str) -> io::Result<Self> {
        let remote = server_addr.to_socket_addrs()?.next().ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("Could not resolve server address: {server_addr}"),
            )
        })?;
        let bind_addr = if remote.is_ipv6() {
            net::BIND_ADDR_V6
        } else {
            net::BIND_ADDR
        };

        let socket = UdpSocket::bind(bind_addr)?;
        socket.set_nonblocking(true)?;
        socket.connect(remote)?;
        println!("Connected UDP client to {remote}");

        Ok(Self {
            socket,
            buf: [0u8; net::RECV_BUF_SIZE],
            packet_timer: 0.0,
            pending_shoot: false,
        })
    }

    /// Drains all pending server datagrams and applies them to `state`.
    pub fn poll_packets(&mut self, state: &mut ClientState) {
        while let Ok(len) = self.socket.recv(&mut self.buf) {
            match protocol::deserialize_packet(&self.buf[..len]) {
                Ok(Packet::ServerSnap(snapshot)) => state.apply_snapshot(snapshot),
                Ok(Packet::AssignTank(id)) => state.assign_local_tank(id),
                Ok(other) => eprintln!("Ignoring unexpected packet from server: {other:?}"),
                Err(err) => eprintln!("Failed to deserialize packet: {err}"),
            }
        }
    }

    /// Sends `frame` once the fixed packet interval has elapsed.
    ///
    /// Latches `shoot` across render frames so brief taps between network ticks are not lost.
    pub fn send_input_if_due(&mut self, dt: f32, mut frame: InputFrame) {
        self.pending_shoot |= frame.shoot;
        self.packet_timer += dt;
        if self.packet_timer < net::PACKET_INTERVAL {
            return;
        }
        self.packet_timer -= net::PACKET_INTERVAL;

        frame.shoot = self.pending_shoot;
        self.pending_shoot = false;

        match protocol::serialize_packet(&Packet::Input(frame)) {
            Ok(bytes) => {
                let _ = self.socket.send(&bytes);
            }
            Err(err) => eprintln!("Failed to serialize InputFrame: {err}"),
        }
    }
}
