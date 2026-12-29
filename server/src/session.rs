//! Connected UDP client session tracking, sequence filtering, and timeouts.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::time::{Duration, Instant};

/// Per-client network session tracked by the shard server.
#[derive(Debug)]
pub struct ClientSession {
    pub tank_id: u32,
    last_seq: Option<u32>,
    last_seen: Instant,
}

impl ClientSession {
    #[must_use]
    pub fn new(tank_id: u32, now: Instant) -> Self {
        Self {
            tank_id,
            last_seq: None,
            last_seen: now,
        }
    }

    pub fn touch(&mut self, now: Instant) {
        self.last_seen = now;
    }

    #[must_use]
    pub fn is_timed_out(&self, now: Instant, timeout: Duration) -> bool {
        now.duration_since(self.last_seen) > timeout
    }

    /// Returns `true` if `seq` is strictly newer than the last accepted sequence number
    /// (handling `u32` wraparound via serial-number arithmetic).
    pub fn accept_seq(&mut self, seq: u32) -> bool {
        let is_newer = match self.last_seq {
            None => true,
            Some(last) => (seq.wrapping_sub(last) as i32) > 0,
        };
        if is_newer {
            self.last_seq = Some(seq);
        }
        is_newer
    }
}

/// Active client sessions indexed by UDP source address.
#[derive(Default)]
pub struct ClientRegistry {
    sessions: HashMap<SocketAddr, ClientSession>,
}

impl ClientRegistry {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.sessions.is_empty()
    }

    #[must_use]
    pub fn contains(&self, addr: &SocketAddr) -> bool {
        self.sessions.contains_key(addr)
    }

    /// Looks up an existing session or inserts a new one via `spawn_tank`.
    /// Returns `(&mut ClientSession, joined)` where `joined` is `true` on first contact.
    pub fn get_or_insert_with(
        &mut self,
        addr: SocketAddr,
        now: Instant,
        spawn_tank: impl FnOnce() -> u32,
    ) -> (&mut ClientSession, bool) {
        let mut joined = false;
        let session = self.sessions.entry(addr).or_insert_with(|| {
            joined = true;
            ClientSession::new(spawn_tank(), now)
        });
        session.touch(now);
        (session, joined)
    }

    /// Removes all sessions that have been silent longer than `timeout`,
    /// returning their `(addr, tank_id)` pairs so the caller can despawn them.
    pub fn prune_timed_out(&mut self, now: Instant, timeout: Duration) -> Vec<(SocketAddr, u32)> {
        let mut expired = Vec::new();
        self.sessions.retain(|&addr, session| {
            if session.is_timed_out(now, timeout) {
                expired.push((addr, session.tank_id));
                false
            } else {
                true
            }
        });
        expired
    }

    /// Looks up the session associated with `tank_id`, if present.
    #[must_use]
    pub fn addr_for_tank(&self, tank_id: u32) -> Option<SocketAddr> {
        self.sessions
            .iter()
            .find(|(_, s)| s.tank_id == tank_id)
            .map(|(&addr, _)| addr)
    }

    /// Removes a client session by its `tank_id`, returning its UDP address if present.
    pub fn remove_by_tank_id(&mut self, tank_id: u32) -> Option<SocketAddr> {
        let addr = self.addr_for_tank(tank_id)?;
        self.sessions.remove(&addr);
        Some(addr)
    }

    /// Registers a client session for a tank transferred in from another shard or checkpoint.
    pub fn insert_transferred(&mut self, addr: SocketAddr, tank_id: u32, now: Instant) {
        self.sessions.insert(addr, ClientSession::new(tank_id, now));
    }

    /// Ensures `addr` is bound to `tank_id` without resetting `last_seq` if already registered.
    pub fn ensure_transferred(&mut self, addr: SocketAddr, tank_id: u32, now: Instant) {
        if let Some(session) = self.sessions.get_mut(&addr)
            && session.tank_id == tank_id
        {
            session.touch(now);
            return;
        }
        self.sessions.insert(addr, ClientSession::new(tank_id, now));
    }

    pub fn iter(&self) -> impl Iterator<Item = (SocketAddr, &ClientSession)> {
        self.sessions.iter().map(|(&addr, s)| (addr, s))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accept_seq_rejects_duplicates_and_stale_and_handles_wraparound() {
        let now = Instant::now();
        let mut session = ClientSession::new(1, now);

        assert!(session.accept_seq(0));
        assert!(!session.accept_seq(0));
        assert!(session.accept_seq(5));
        assert!(!session.accept_seq(3));

        // Wraparound across u32::MAX -> 0
        let mut wrapped = ClientSession::new(2, now);
        assert!(wrapped.accept_seq(u32::MAX));
        assert!(wrapped.accept_seq(0));
        assert!(!wrapped.accept_seq(u32::MAX));
    }

    #[test]
    fn registry_prunes_only_timed_out_clients() {
        let start = Instant::now();
        let timeout = Duration::from_secs(3);
        let mut registry = ClientRegistry::new();

        let a: SocketAddr = "127.0.0.1:40001".parse().unwrap();
        let b: SocketAddr = "127.0.0.1:40002".parse().unwrap();

        let (_, joined_a) = registry.get_or_insert_with(a, start, || 1);
        let (_, joined_b) = registry.get_or_insert_with(b, start + Duration::from_secs(2), || 2);
        assert!(joined_a && joined_b);

        let expired = registry.prune_timed_out(start + Duration::from_secs(4), timeout);
        assert_eq!(expired, vec![(a, 1)]);
        assert_eq!(registry.iter().count(), 1);
    }
}
