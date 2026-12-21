use glam::Vec2;
use postcard::Error;
use serde::{Deserialize, Serialize};

/// Maximum UDP datagram payload buffer size shared by client and server.
pub const MAX_DATAGRAM_BYTES: usize = 2048;

/// Default UDP port for the shard server (matches forwarded UDP port 25565).
pub const DEFAULT_SERVER_PORT: u16 = 25565;

/// Default wildcard UDP bind address so the shard server accepts LAN and forwarded WAN traffic.
pub const DEFAULT_SERVER_BIND_ADDR: &str = "0.0.0.0:25565";

/// Default local shard server UDP endpoint for clients (used before dynamic discovery).
pub const DEFAULT_SERVER_ADDR: &str = "127.0.0.1:25565";

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
pub enum Packet {
    Input(InputFrame),
    TankSnap(TankSnapshot),
    ServerSnap(ServerSnapshot),
    AssignTank(u32),
}

#[derive(Clone, Copy, Debug, PartialEq, Deserialize, Serialize)]
pub struct InputFrame {
    pub seq: u32,
    pub move_dir: Vec2,
    pub aim_world: Vec2,
    pub shoot: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Deserialize, Serialize, Default)]
pub struct TankSnapshot {
    pub id: u32,
    pub position: Vec2,
    pub rotation: f32,
    pub aim_angle: f32,
}

#[derive(Clone, Copy, Debug, PartialEq, Deserialize, Serialize)]
pub struct BulletSnapshot {
    pub position: Vec2,
}

#[derive(Clone, Copy, Debug, PartialEq, Deserialize, Serialize)]
pub struct ImpactSnapshot {
    pub position: Vec2,
    pub ttl: f32,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
pub struct ServerSnapshot {
    pub tick: u64,
    pub tanks: Vec<TankSnapshot>,
    pub bullets: Vec<BulletSnapshot>,
    pub impacts: Vec<ImpactSnapshot>,
}

pub fn serialize_packet(packet: &Packet) -> Result<Vec<u8>, Error> {
    postcard::to_allocvec(packet)
}

pub fn deserialize_packet(bytes: &[u8]) -> Result<Packet, Error> {
    postcard::from_bytes(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn setup() -> Vec<Packet> {
        let frame = InputFrame {
            seq: 1,
            move_dir: Vec2::new(1.0, 3.0),
            aim_world: Vec2::new(500.0, 250.0),
            shoot: true,
        };

        let tank1_snap = TankSnapshot {
            id: 420,
            position: Vec2::new(345.67, 111.222),
            rotation: 0.69,
            aim_angle: 1.25,
        };

        let tank2_snap = TankSnapshot {
            id: 69,
            position: Vec2::new(2340.344, 12.432),
            rotation: 0.333,
            aim_angle: -0.5,
        };

        let server_snap = ServerSnapshot {
            tick: 1000,
            tanks: vec![tank1_snap, tank2_snap],
            bullets: vec![BulletSnapshot {
                position: Vec2::new(400.0, 200.0),
            }],
            impacts: vec![ImpactSnapshot {
                position: Vec2::new(510.0, 305.0),
                ttl: 0.15,
            }],
        };

        vec![
            Packet::Input(frame),
            Packet::TankSnap(tank1_snap),
            Packet::TankSnap(tank2_snap),
            Packet::ServerSnap(server_snap),
            Packet::AssignTank(420),
        ]
    }

    #[test]
    fn test_serde() {
        let packets = setup();

        for packet in packets {
            let serialized = serialize_packet(&packet)
                .unwrap_or_else(|e| panic!("Serialization failed with following error: {}", e));
            let roundtrip_packet = deserialize_packet(&serialized)
                .unwrap_or_else(|e| panic!("Deserialization failed with following error: {}", e));

            assert_eq!(packet, roundtrip_packet);
        }
    }
}
