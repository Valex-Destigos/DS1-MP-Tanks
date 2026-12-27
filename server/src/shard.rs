//! Authoritative UDP shard server event loop and packet routing.

use crate::config::net;
use crate::session::ClientRegistry;
use protocol::{self, InputFrame, Packet};
use simulation::World;
use std::io;
use std::net::SocketAddr;
use std::time::{Duration, Instant};
use tokio::net::UdpSocket;
use tokio::time::{self, MissedTickBehavior};

/// Single-shard authoritative UDP game server.
pub struct ShardServer {
    socket: UdpSocket,
    world: World,
    clients: ClientRegistry,
    buf: [u8; net::RECV_BUF_SIZE],
    client_timeout: Duration,
}

impl ShardServer {
    /// Binds the UDP socket to `bind_addr` and initializes an empty simulation world.
    pub async fn bind(bind_addr: &str) -> io::Result<Self> {
        let socket = UdpSocket::bind(bind_addr).await?;
        println!("Shard server listening on {bind_addr}");

        Ok(Self {
            socket,
            world: World::new(),
            clients: ClientRegistry::new(),
            buf: [0u8; net::RECV_BUF_SIZE],
            client_timeout: Duration::from_secs_f32(net::CLIENT_TIMEOUT_SECS),
        })
    }

    /// Returns the local UDP socket address this shard server is bound to.
    pub fn local_addr(&self) -> io::Result<SocketAddr> {
        self.socket.local_addr()
    }

    /// Runs the combined UDP receive + fixed-rate simulation tick loop indefinitely.
    pub async fn run(&mut self) -> io::Result<()> {
        let mut tick_interval = time::interval(Duration::from_secs_f32(net::TICK_DT));
        tick_interval.set_missed_tick_behavior(MissedTickBehavior::Skip);

        loop {
            tokio::select! {
                recv = self.socket.recv_from(&mut self.buf) => {
                    match recv {
                        Ok((len, addr)) => self.handle_datagram(len, addr).await,
                        // On Windows, an ICMP Port Unreachable from a closed client triggers
                        // ConnectionReset on the next recv_from; ignore it so the server stays up.
                        Err(err) if err.kind() == io::ErrorKind::ConnectionReset => {}
                        Err(err) => eprintln!("UDP recv error: {err}"),
                    }
                }
                _ = tick_interval.tick() => {
                    self.step_and_broadcast().await;
                }
            }
        }
    }

    async fn handle_datagram(&mut self, len: usize, addr: SocketAddr) {
        let Ok(packet) = protocol::deserialize_packet(&self.buf[..len]) else {
            eprintln!("Dropping malformed packet ({len} bytes) from {addr}");
            return;
        };

        match packet {
            Packet::Join { name } => self.handle_join(addr, name).await,
            Packet::Input(frame) => self.handle_input(addr, frame).await,
            other => eprintln!("Ignoring unexpected packet from {addr}: {other:?}"),
        }
    }

    async fn handle_join(&mut self, addr: SocketAddr, name: String) {
        let now = Instant::now();
        let world = &mut self.world;
        let (session, joined) = self
            .clients
            .get_or_insert_with(addr, now, || world.spawn_tank());

        let tank_id = session.tank_id;
        world.set_tank_name(tank_id, &name);
        if joined {
            let label = world.tank(tank_id).map_or("?", |t| t.name.as_str());
            println!("Client {addr} joined as {label} (tank #{tank_id})");
        }
        self.send_packet(&Packet::AssignTank(tank_id), addr).await;
    }

    async fn handle_input(&mut self, addr: SocketAddr, frame: InputFrame) {
        let now = Instant::now();
        let world = &mut self.world;
        let (session, joined) = self
            .clients
            .get_or_insert_with(addr, now, || world.spawn_tank());

        let tank_id = session.tank_id;
        if session.accept_seq(frame.seq) {
            world.set_input(tank_id, frame);
        }

        if joined {
            println!("Client {addr} joined as tank #{tank_id}");
            self.send_packet(&Packet::AssignTank(tank_id), addr).await;
        }
    }

    async fn step_and_broadcast(&mut self) {
        if self.clients.is_empty() {
            return;
        }

        for (addr, tank_id) in self
            .clients
            .prune_timed_out(Instant::now(), self.client_timeout)
        {
            println!("Client {addr} (tank #{tank_id}) timed out");
            self.world.remove_tank(tank_id);
        }

        if self.clients.is_empty() {
            return;
        }

        self.world.step(net::TICK_DT);

        let snapshot = Packet::ServerSnap(self.world.snapshot());
        let Ok(bytes) = protocol::serialize_packet(&snapshot) else {
            eprintln!("Failed to serialize ServerSnapshot");
            return;
        };

        let resend_assignment = self.world.tick.is_multiple_of(net::ASSIGN_RESEND_TICKS);
        let recipients: Vec<(SocketAddr, u32)> = self
            .clients
            .iter()
            .map(|(addr, session)| (addr, session.tank_id))
            .collect();

        for (addr, tank_id) in recipients {
            if resend_assignment {
                self.send_packet(&Packet::AssignTank(tank_id), addr).await;
            }
            if let Err(err) = self.socket.send_to(&bytes, addr).await {
                eprintln!("Failed to send snapshot to {addr}: {err}");
            }
        }
    }

    async fn send_packet(&self, packet: &Packet, addr: SocketAddr) {
        let Ok(bytes) = protocol::serialize_packet(packet) else {
            eprintln!("Failed to serialize packet for {addr}");
            return;
        };
        if let Err(err) = self.socket.send_to(&bytes, addr).await {
            eprintln!("Failed to send packet to {addr}: {err}");
        }
    }
}
