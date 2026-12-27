# AGENTS.md — DS1 MP Tanks

This file provides concise architectural context and repository conventions for agents working in this workspace.

## Workspace Architecture
- `protocol`: Pure wire types, `postcard` serialization helpers, and shared network defaults. No OS sockets, no `tokio`.
- `simulation`: Pure deterministic game simulation (`World`, `Tank`, `WorldMap`, physics). No networking, `tokio`, or rendering.
- `matchmaster`: Reusable cluster coordination algorithms (topology, heartbeat failure detection, checkpoints, Bully election, total-order sequencer, Byzantine Ed25519/SHA-256 verification).
- `server`: Unified Tokio node binary. Every node acts as a Shard Worker and can assume or relinquish the Matchmaster role dynamically.
- `client`: Macroquad 2D client with UDP multicast discovery and non-blocking UDP input/snapshot networking.

## Strict Design Constraints
- **Layer 4 only**: Raw `tokio::net::UdpSocket`, `tokio::net::TcpListener`/`TcpStream`, `socket2`, and `tokio-util::codec::LengthDelimitedCodec`. No RPC frameworks, message brokers, or off-the-shelf consensus crates (no Raft/Paxos/gRPC/NATS).
- **Code style**: Small focused functions, extracted `config.rs` constants modules, `//!` module docs, `///` docs on public APIs, `#[must_use]` on pure getters, Rust 2024 edition, `postcard` wire encoding.
- **No physical divider at sector boundary**: Sectors meet across a clear overlap zone where tanks replicate as ghosts before authoritative handoff.

## Testing & Platform Rules
- Always bind ephemeral ports (`127.0.0.1:0`) and unique multicast ports in async tests so tests never collide.
- **Windows UDP multicast**: Always set `SO_REUSEADDR` before binding, bind to `0.0.0.0:<port>` (never directly to the multicast group IP), call `join_multicast_v4(&group, &Ipv4Addr::UNSPECIFIED)`, call `set_multicast_loop_v4(true)`, and set `nonblocking(true)` before converting to `tokio::net::UdpSocket`.
- Ignore `io::ErrorKind::ConnectionReset` on UDP `recv_from` on Windows (ICMP Port Unreachable artifact).

## Verification & Git Workflow
1. Branch from `main`: `<issue>-issue-<issue>-<kebab-slug>`.
2. Run:
   - `cargo fmt --all -- --check`
   - `cargo clippy --workspace --all-targets -- -D warnings`
   - `cargo test --workspace`
3. Self-review `git diff main...HEAD`, refine if needed, re-verify.
4. Commit with Conventional Commits, push, open PR with `Closes #<issue>`, merge via `gh pr merge --merge --delete-branch`, and verify the issue is closed.
