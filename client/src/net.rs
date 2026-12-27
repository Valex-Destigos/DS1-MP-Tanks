//! Non-blocking client UDP transport supporting dynamic shard redirection.

use crate::config::net;
use crate::state::ClientState;
use protocol::{InputFrame, Packet};
use std::io;
use std::net::{SocketAddr, ToSocketAddrs, UdpSocket};

/// Manages the client's unconnected non-blocking UDP socket so shard handoffs
/// can seamlessly redirect traffic to a new worker endpoint.
pub struct NetworkClient {
    socket: UdpSocket,
    server_addr: SocketAddr,
    buf: [u8; net::RECV_BUF_SIZE],
    packet_timer: f32,
    pending_shoot: bool,
    force_send_input: bool,
    player_name: String,
    join_retry_timer: f32,
}

impl NetworkClient {
    /// Binds an ephemeral UDP socket on any interface targeting `server_addr`.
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
        println!("Targeting shard UDP endpoint {remote}");

        let client = Self {
            socket,
            server_addr: remote,
            buf: [0u8; net::RECV_BUF_SIZE],
            packet_timer: 0.0,
            pending_shoot: false,
            force_send_input: false,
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
        self.send_packet(&packet);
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
        loop {
            match self.socket.recv_from(&mut self.buf) {
                Ok((len, src)) => {
                    if let Ok(packet) = protocol::deserialize_packet(&self.buf[..len]) {
                        self.handle_packet(packet, src, state);
                    }
                }
                Err(err)
                    if err.kind() == io::ErrorKind::WouldBlock
                        || err.kind() == io::ErrorKind::ConnectionReset =>
                {
                    break;
                }
                Err(err) => {
                    eprintln!("Client UDP recv error: {err}");
                    break;
                }
            }
        }
    }

    /// Sends `frame` once the fixed packet interval has elapsed.
    ///
    /// Latches `shoot` across render frames so brief taps between network ticks are not lost.
    pub fn send_input_if_due(&mut self, dt: f32, mut frame: InputFrame) {
        self.pending_shoot |= frame.shoot;
        self.packet_timer += dt;
        if self.force_send_input {
            self.force_send_input = false;
            self.packet_timer = 0.0;
        } else if self.packet_timer < net::PACKET_INTERVAL {
            return;
        } else {
            self.packet_timer -= net::PACKET_INTERVAL;
        }

        frame.shoot = self.pending_shoot;
        self.pending_shoot = false;

        self.send_packet(&Packet::Input(frame));
    }

    fn handle_packet(&mut self, packet: Packet, src: SocketAddr, state: &mut ClientState) {
        match packet {
            Packet::ServerSnap(snapshot) => {
                if src == self.server_addr {
                    state.apply_snapshot(snapshot);
                }
            }
            Packet::AssignTank { tank_id, region_id } => {
                if src == self.server_addr {
                    state.assign_local_tank(tank_id, region_id);
                }
            }
            Packet::RegionLayout { epoch, regions } => {
                if src == self.server_addr {
                    state.apply_region_layout(epoch, regions);
                }
            }
            Packet::RedirectShard {
                tank_id,
                new_udp_addr,
                region_id,
            } => {
                if self.server_addr == new_udp_addr && state.current_region == Some(region_id) {
                    return;
                }
                println!("Redirected tank #{tank_id} to Region #{region_id} at {new_udp_addr}");
                self.server_addr = new_udp_addr;
                state.on_shard_redirect(region_id);
                if tank_id == 0 {
                    self.send_join();
                } else {
                    self.send_packet(&Packet::ResumeTank {
                        tank_id,
                        name: self.player_name.clone(),
                    });
                }
                self.force_send_input = true;
            }
            other => eprintln!("Ignoring unexpected packet from {src}: {other:?}"),
        }
    }

    fn send_packet(&self, packet: &Packet) {
        match protocol::serialize_packet(packet) {
            Ok(bytes) => {
                let _ = self.socket.send_to(&bytes, self.server_addr);
            }
            Err(err) => eprintln!("Failed to serialize packet: {err}"),
        }
    }
}
