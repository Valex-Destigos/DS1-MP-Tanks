//! Authoritative UDP shard server event loop and packet routing.

use crate::config::{game, net};
use crate::session::ClientRegistry;
use glam::Vec2;
use protocol::{self, InputFrame, Packet, ServerSnapshot, TankSnapshot};
use std::collections::BTreeMap;
use std::io;
use std::net::SocketAddr;
use std::time::{Duration, Instant};
use tokio::net::UdpSocket;
use tokio::time::{self, MissedTickBehavior};

/// Single-shard authoritative UDP game server (minimal in-memory tank state for Issue #3).
pub struct ShardServer {
    socket: UdpSocket,
    tick: u64,
    next_tank_id: u32,
    tanks: BTreeMap<u32, TankSnapshot>,
    inputs: BTreeMap<u32, InputFrame>,
    clients: ClientRegistry,
    buf: [u8; net::RECV_BUF_SIZE],
    client_timeout: Duration,
}

impl ShardServer {
    /// Binds the UDP socket to `bind_addr` and initializes an empty tank registry.
    pub async fn bind(bind_addr: &str) -> io::Result<Self> {
        let socket = UdpSocket::bind(bind_addr).await?;
        println!("Shard server listening on {bind_addr}");

        Ok(Self {
            socket,
            tick: 0,
            next_tank_id: game::INITIAL_TANK_ID,
            tanks: BTreeMap::new(),
            inputs: BTreeMap::new(),
            clients: ClientRegistry::new(),
            buf: [0u8; net::RECV_BUF_SIZE],
            client_timeout: Duration::from_secs_f32(net::CLIENT_TIMEOUT_SECS),
        })
    }

    /// Runs the combined UDP receive + fixed-rate snapshot tick loop indefinitely.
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
            Packet::Input(frame) => self.handle_input(addr, frame).await,
            other => eprintln!("Ignoring unexpected packet from {addr}: {other:?}"),
        }
    }

    async fn handle_input(&mut self, addr: SocketAddr, frame: InputFrame) {
        let now = Instant::now();
        let next_tank_id = &mut self.next_tank_id;
        let tanks = &mut self.tanks;

        let (session, joined) = self.clients.get_or_insert_with(addr, now, || {
            let id = *next_tank_id;
            *next_tank_id = next_tank_id.wrapping_add(1);
            tanks.insert(
                id,
                TankSnapshot {
                    id,
                    position: game::SPAWN_POS,
                    rotation: 0.0,
                    aim_angle: 0.0,
                },
            );
            id
        });

        let tank_id = session.tank_id;
        if session.accept_seq(frame.seq) {
            self.inputs.insert(tank_id, frame);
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
            self.tanks.remove(&tank_id);
            self.inputs.remove(&tank_id);
        }

        if self.clients.is_empty() {
            return;
        }

        self.step_tanks(net::TICK_DT);

        let snapshot = Packet::ServerSnap(ServerSnapshot {
            tick: self.tick,
            tanks: self.tanks.values().copied().collect(),
        });
        let Ok(bytes) = protocol::serialize_packet(&snapshot) else {
            eprintln!("Failed to serialize ServerSnapshot");
            return;
        };

        let resend_assignment = self.tick.is_multiple_of(net::ASSIGN_RESEND_TICKS);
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

    fn step_tanks(&mut self, dt: f32) {
        for (id, tank) in &mut self.tanks {
            let Some(input) = self.inputs.get(id) else {
                continue;
            };
            if input.move_dir.length_squared() > game::INPUT_DEADZONE_SQ {
                let dir = input.move_dir.normalize();
                tank.position += dir * game::TANK_SPEED * dt;
                tank.rotation = dir.to_angle();
            }
            let to_aim: Vec2 = input.aim_world - tank.position;
            if to_aim.length_squared() > game::MIN_AIM_DIST_SQ {
                tank.aim_angle = to_aim.to_angle();
            }
        }
        self.tick += 1;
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
