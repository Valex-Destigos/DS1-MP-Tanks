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
    player_name: String,
    join_retry_timer: f32,
}

impl NetworkClient {
    /// Binds an ephemeral UDP socket on any interface and connects it to `server_addr`.
    pub fn connect(server_addr: &str, player_name: String) -> io::Result<Self> {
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

        let client = Self {
            socket,
            buf: [0u8; net::RECV_BUF_SIZE],
            packet_timer: 0.0,
            pending_shoot: false,
            player_name,
            join_retry_timer: 0.0,
        };
        client.send_join();
        Ok(client)
    }

    /// Sends the player's `Join` packet so the server assigns their display name.
    pub fn send_join(&self) {
        if self.player_name.is_empty() {
            return;
        }
        let packet = Packet::Join {
            name: self.player_name.clone(),
        };
        if let Ok(bytes) = protocol::serialize_packet(&packet) {
            let _ = self.socket.send(&bytes);
        }
    }

    /// Re-sends `Join` periodically until the server assigns a local tank ID.
    pub fn retry_join_if_unassigned(&mut self, dt: f32, state: &ClientState) {
        if state.local_tank_id.is_some() || self.player_name.is_empty() {
            return;
        }
        self.join_retry_timer += dt;
        if self.join_retry_timer >= 0.5 {
            self.join_retry_timer = 0.0;
            self.send_join();
        }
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
