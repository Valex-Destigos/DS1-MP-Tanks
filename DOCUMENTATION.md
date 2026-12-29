# DS1 MP Tanks — Technical Documentation

## 1. System Overview

DS1 MP Tanks is a distributed 2D multiplayer tank game written in Rust (2024 edition). The arena is partitioned into dynamic 2D rectangular regions distributed across multiple server nodes. Every server node runs the same binary and acts as a **Shard Worker**; one node dynamically acts as the **Matchmaster** (cluster coordinator).

### Workspace Structure

| Crate | Type | Responsibility |
| --- | --- | --- |
| `protocol` | library | Wire types (`Packet`, `DiscoveryPacket`, `ShardMeshMessage`), `Rect`/`Region` geometry, `postcard` serialization helpers, default ports/addresses. No sockets or `tokio`. |
| `simulation` | library | Deterministic 2D game physics (`World`, `Tank`, `WorldMap`, projectiles, power-ups) and spatial boundary rules (`sector.rs`). No networking or rendering. |
| `matchmaster` | library | Pure, transport-agnostic distributed algorithms: cluster topology & load balancing, heartbeat failure detection, checkpoint store, Bully election, total-order sequencer/hold-back queue, and Byzantine fault detection. |
| `server` | binary | Unified Tokio server node: UDP client loop, UDP multicast discovery, TCP ShardMesh, simulation tick loop, coordination integration, and Matchmaster stdin admin console. |
| `client` | binary | Macroquad 2D game client: UDP multicast discovery, non-blocking UDP input/snapshot loop, fixed-FOV letterboxed camera, snapshot interpolation, and dynamic N-region rendering. |
| `debug` | binary | Passive read-only Macroquad cluster visualizer displaying the full arena, all shards, authoritative vs. ghost entities, boundary zones, and cluster health telemetry. |

### Design Constraints

- **Layer 4 transport only**: All networking uses raw `tokio::net::UdpSocket`, `tokio::net::TcpListener`/`TcpStream`, `socket2`, and `tokio-util::codec::LengthDelimitedCodec`. No RPC frameworks, message brokers, or external consensus crates are used.
- **No wall at shard boundaries**: Adjacent regions meet across an open overlap zone. Tanks and bullets replicate as ghosts before authoritative handoff.
- **Unified server binary**: Any worker node can become Matchmaster through Bully election and step back down if a higher-ID node joins.

---

## 2. System and Failure Models

*Relevant lectures: `01 Introduction`, `02 ds`, `03 models New`, `14 Fault Tolerance`.*

- **Timing model (partially synchronous)**:
  - Inter-server links are assumed reliable (TCP) with bounded normal latency so timeout-based failure detection (`1500 ms`) and Bully election timeouts (`600 ms` / `1500 ms`) make progress during stable periods.
  - Game simulation runs at a fixed `30 Hz` tick (`TICK_DT = 1/30 s`), decoupled from wall-clock synchronization between nodes. Logical sequence numbers (`seq`) and topology epochs (`topology_epoch`) order state transitions instead of physical clocks.
- **Failure models handled**:
  - **Crash-stop (fail-silent)**: Worker nodes and the Matchmaster can crash at any time. Detected via missed TCP heartbeats and recovered via Bully re-election and checkpoint takeover.
  - **Byzantine coordinator faults**: A faulty or malicious Matchmaster sending tampered payloads, invalid signatures, or conflicting event sequences (equivocation) to different workers is detected cryptographically, proven to all peers, excluded from leadership, and replaced via Bully election.
  - **Network packet loss / reordering (client UDP)**: Client-server gameplay traffic runs over unreliable UDP; stale inputs are dropped using serial-number sequence filtering, and critical control packets (`AssignTank`, `RedirectShard`) are resent periodically or on retransmission.

---

## 3. Networking, Framing, and Discovery

*Relevant lectures: `04 networking`, `06 Interprocess com`.*

### Transport Split

- **UDP (`server/src/shard.rs`, `client/src/net.rs`, `debug/src/net.rs`)**:
  - Client ↔ shard gameplay (`Join`, `Input`, `ServerSnap`, `AssignTank`, `RedirectShard`, `ResumeTank`, `RegionLayout`).
  - Passive observer telemetry (`DebugSubscribe`, `DebugShardSnap`).
  - Buffer limit: `MAX_DATAGRAM_BYTES = 8192`.
  - Default server UDP port: `25565` (binds `0.0.0.0:25565`).
  - On Windows, `io::ErrorKind::ConnectionReset` on `recv_from` (ICMP Port Unreachable artifact) is ignored.
- **TCP ShardMesh (`server/src/mesh.rs`)**:
  - Full-mesh persistent TCP connections between server nodes for all control, replication, election, sequencing, checkpoint, and migration traffic (`ShardMeshMessage`).
  - Default server TCP port: `26565` (binds `0.0.0.0:26565`).
  - Uses `TCP_NODELAY` to avoid Nagle buffering latency on small control frames.
  - Uses `tokio_util::codec::LengthDelimitedCodec` (length-prefixed frames) over the byte stream to preserve message boundaries.
  - **Handshake & deduplication**: Both sides exchange `ShardMeshMessage::Hello(ClusterNodeInfo)` immediately upon connect. If two nodes dial each other simultaneously, duplicate connections are broken deterministically: the connection initiated by the higher `NodeId` replaces/is preferred, avoiding duplicate sockets per peer.
- **Serialization (`protocol/src/lib.rs`)**:
  - All wire structs are encoded in compact binary using `serde` + `postcard` (`to_allocvec` / `from_bytes`).

### UDP Multicast Discovery (`server/src/discovery.rs`, `client/src/discovery.rs`)

- **Group**: `239.255.0.1:9000` (`DEFAULT_MULTICAST_ADDR` / `DEFAULT_MULTICAST_PORT`).
- **Windows-compatible socket setup** (`bind_multicast_socket`):
  1. Set `SO_REUSEADDR` (and `SO_REUSEPORT` on Unix) before binding.
  2. Bind to `0.0.0.0:<port>` (never directly to the multicast IP).
  3. Call `join_multicast_v4(&group, &Ipv4Addr::UNSPECIFIED)`.
  4. Enable `set_multicast_loop_v4(true)` so local processes on the same host receive each other's packets.
  5. Set `nonblocking(true)` before converting to `tokio::net::UdpSocket`.
- **Protocol (`DiscoveryPacket`)**:
  - On startup, a server sends `Probe { requester: Server(self_info) }` and an immediate `Announce(self_info)`, then repeats `Announce` every `1000 ms`.
  - Any server receiving a `Probe` records the sender (if it is a server) and replies unicast with `Response { nodes }` containing itself and all known peers in its `ClusterDirectory`.
  - Clients send `Probe { requester: Client }` every `300 ms` up to `1200 ms`, preferring the active **Matchmaster** (which distributes new joins round-robin across all active regions/shards via `RedirectShard`), else `DEFAULT_REGION_A` (`1`), else any active non-standby shard, else falling back to `127.0.0.1:25565` (or explicit CLI address).
- **Connection loop & dead-peer eviction**:
  - Every `500 ms`, `ShardServer::connect_discovered_peers` calls `mesh.ensure_connected(peer)` for entries in `ClusterDirectory`.
  - When a peer crashes (`handle_worker_crash`, leader crash detection) or disconnects (`PeerDisconnected`), it is removed from `ClusterDirectory` so surviving nodes stop dialing a dead TCP port. When the node restarts, its new multicast `Probe`/`Announce` immediately re-registers and reconnects it.

### Client Session Tracking (`server/src/session.rs`)

- Sessions are indexed by UDP `SocketAddr` in `ClientRegistry`.
- **Input ordering**: `ClientSession::accept_seq` rejects duplicate and out-of-order UDP input frames using signed wrap-around arithmetic: `(seq.wrapping_sub(last) as i32) > 0`.
- **Timeouts**: Clients silent for more than `3.0 s` (`CLIENT_TIMEOUT_SECS`) are pruned and their tank is despawned.
- **Assignment reliability**: `AssignTank` is sent on join/handoff and re-sent every `30` ticks (`1 s`) to recover from initial UDP drops.

---

## 4. Spatial Sharding, Ghost Replication, and Handoff

*Relevant lectures: `02 ds`, `13 replication`.*

### 2D Rectangular Partitioning (`protocol/src/lib.rs`, `simulation/src/sector.rs`)

- The arena (`2000 x 1400`) is tiled by non-overlapping axis-aligned `Region { id: RegionId, bounds: Rect }` entries.
- Default startup layout is two vertical halves:
  - `Region #1` (`DEFAULT_REGION_A`): `x ∈ [0, 1000]`, `y ∈ [0, 1400]`
  - `Region #2` (`DEFAULT_REGION_B`): `x ∈ [1000, 2000]`, `y ∈ [0, 1400]`
- Space partitioning uses half-open containment `[min_x, max_x) × [min_y, max_y)` (inclusive on outer arena edges) via `Rect::contains_partition`, so every point belongs to exactly one region.

### Decoupled Boundary Zones

Around every region `R`, two separate margin bands operate without any physical barrier:

1. **Inner handoff hysteresis band (`HANDOFF_HALF_WIDTH = 240.0`)**:
   - An authoritative tank owned by `R` stays owned by `R` until it leaves `R.bounds.inflated(240.0)`.
   - Prevents rapid ping-pong handoffs when a player drives back and forth along a split line.
2. **Outer ghost-visibility band**:
   - Because a neighbor tank can roam up to `HANDOFF_HALF_WIDTH` (`240`) past its own border before handoff, and its fixed camera extends half a viewport (`GHOST_VISIBILITY_MARGIN = 640.0`) beyond its position:
     - **Bullet ghost zone** for neighbor `R_j`: `R_j.bounds.inflated(240.0 + 640.0)` = `880.0` px past `R_j`'s edge.
     - **Tank ghost zone** for neighbor `R_j`: `R_j.bounds.inflated(240.0 + 640.0 + TANK_GHOST_PADDING)` where `TANK_GHOST_PADDING = COLLISION_RADIUS (22) + BARREL_LENGTH (34) + BULLET_RADIUS (5) = 61.0` px. This guarantees a firing tank is always visible as a ghost whenever its spawned muzzle bullet is visible.

### Multi-Neighbor Ghost Replication (`server/src/shard.rs`, `simulation/src/world.rs`)

- Works uniformly across X edges, Y edges, and 4-way corners (`ghost_target_regions_for_tank`, `ghost_target_regions_for_bullet`).
- Each tick, for every `(owned_region, neighbor_region)` pair:
  - The owner exports authoritative tanks inside `neighbor_region`'s tank ghost zone and authoritative bullets inside `neighbor_region`'s bullet ghost zone, sending `ShardMeshMessage::GhostSync { source_region, ghosts, ghost_bullets }` over TCP.
  - Clear messages (empty `GhostSync`) are sent once when all entities leave the overlap band (tracked via `had_ghosts_in_overlap`).
- On the receiving shard, `World` stores ghosts in maps keyed by `source_region` (`BTreeMap<RegionId, ...>`) so updates from one neighbor never overwrite another neighbor's ghosts.
- Ghost tanks and ghost bullets are merged into outgoing `ServerSnapshot`s so clients see nearby entities across shard boundaries. Ghost bullets advance smoothly between syncs for visual continuity but do not deal duplicate damage on the non-authoritative shard.

### Authoritative Tank Handoff

Triggered when `sector::should_handoff(owner_region, tank.pos, &regions)` returns `Some(target_region)`:

1. **Same-node shortcut**: If the same server owns both `owner_region` and `target_region`, it updates `tank_regions[tank_id] = target_region` and sends `Packet::AssignTank` directly—no TCP transfer or UDP redirect needed.
2. **Cross-node handoff**:
   - Source shard exports `TankTransferState`, removes authoritative ownership, and inserts the tank locally as a **bridge ghost** protected for `HANDOFF_BRIDGE_GRACE_MS = 150 ms` so stale pre-handoff empty `GhostSync` frames from the target cannot briefly blink the tank out for other clients.
   - Source sends TCP `HandoffTransfer { tank, client_udp_addr, target_region }` to the target shard.
   - Source sends UDP `Packet::RedirectShard { tank_id, new_udp_addr, region_id }` to the client (and caches a `RedirectRecord` so late retransmitted UDP inputs also receive `RedirectShard`).
   - Target imports the tank, binds the client session (`ClientRegistry::ensure_transferred`), sends `AssignTank` + an immediate `ServerSnap` to the client, pushes an immediate `GhostSync` back to the source (clearing bridge protection), and replies `HandoffAck`.
   - **Race handling**: If the client's UDP `ResumeTank` arrives at the target *before* TCP `HandoffTransfer`, the target buffers it in `early_resumes` and binds it immediately when `HandoffTransfer` arrives.

### Projectile Boundary Transfer

- When an authoritative bullet exits its owning region's bounds into a different region owned by another node, the source removes the bullet, optionally keeps it as a local ghost if inside its own ghost zone, and sends `ShardMeshMessage::BulletTransfer` over TCP to the new owning node, which spawns it authoritatively.

---

## 5. Distributed Coordination Algorithms (Lecture Core)

All core coordination state machines live in the `matchmaster` crate as pure, deterministic modules (with injectable clocks/timeouts for testing) and are wired into the Tokio event loop in `server/src/shard.rs`.

### 5.1 Crash Failure Detection (`matchmaster/src/health.rs`)

*Lecture: `14 Fault Tolerance` (Failure Detectors).*

- **Mechanism**: Bidirectional push/pull TCP heartbeats (`HeartbeatPing { from, seq }`, `HeartbeatPong { from, seq }`).
- **Constants** (`matchmaster/src/config.rs`):
  - `HEARTBEAT_INTERVAL_MS = 500`
  - `MISSED_HEARTBEATS_LIMIT = 3`
  - `FAILURE_TIMEOUT_MS = 1500` (`3 × 500 ms`)
- **Operation**:
  - **Matchmaster → Workers**: Every `500 ms`, the Matchmaster pings every alive worker. Any worker silent for `>= 1500 ms` is returned once by `HeartbeatTracker::check_crashed_peers(now)`, triggering `handle_worker_crash`.
  - **Workers → Matchmaster**: Every `500 ms`, each worker pings the current Matchmaster. If no ping or pong arrives from the leader for `>= 1500 ms`, `check_leader_crashed(now)` fires, the worker marks the leader crashed in `ClusterMembership`, removes it from `ClusterDirectory`, and starts a Bully election.
- **Liveness reset**: Receiving either a `HeartbeatPing` or `HeartbeatPong` from a peer calls `record_response(sender, now)`, resetting `missed_pings` and `crashed = false`.

### 5.2 Leader Election — Garcia-Molina Bully Algorithm (`matchmaster/src/bully.rs`)

*Lectures: `11 coordination`, `12 elections New`.*

- **Priority**: Strictly numeric `NodeId` (higher `NodeId` wins), filtered by `excluded_leaders` (nodes flagged Byzantine).
- **Messages**: `Election { candidate_id }`, `Answer { responder_id }`, `Coordinator { leader_id, tcp_addr, udp_addr }`.
- **State machine (`ElectionState`)**:
  - `Idle`
  - `WaitingForAnswers { deadline }` (`ELECTION_ANSWER_TIMEOUT_MS = 600 ms`)
  - `WaitingForCoordinator { deadline }` (`COORDINATOR_TIMEOUT_MS = 1500 ms`)
  - Startup grace delay before initial election if no leader is seen: `INITIAL_ELECTION_DELAY_MS = 800 ms`; polled every `100 ms`.
- **Transitions**:
  1. **`start_election(alive, excluded, now)`**:
     - Collects all `id ∈ alive` with `id > my_id` and `id ∉ excluded`.
     - If empty: immediately returns `[BecomeLeader, BroadcastCoordinator { leader_id: my_id }]`.
     - Otherwise: sends `Election` to all higher nodes and enters `WaitingForAnswers`.
  2. **`on_election(from_id, ...)`**:
     - Ignored if `from_id ∈ excluded`.
     - If `my_id > from_id`: sends `Answer { responder_id: my_id }` to `from_id` and calls `start_election` if not already in progress.
  3. **`on_answer(from_id, ...)`**:
     - If `from_id > my_id`, `from_id ∉ excluded`, and state is `WaitingForAnswers`: transitions to `WaitingForCoordinator` (`1500 ms`).
  4. **`on_coordinator(leader_id, ...)`**:
     - If `leader_id ∈ excluded` or `my_id > leader_id`: ignores the claim and starts a new election (bullying lower-ID leaders on rejoin).
     - Otherwise: returns `RecognizeLeader { leader_id }` and enters `Idle`.
  5. **`poll_timeout(...)`**:
     - `WaitingForAnswers` expired → no higher node answered → promotes self (`BecomeLeader`, `BroadcastCoordinator`).
     - `WaitingForCoordinator` expired → higher responder died before announcing → restarts `start_election`.
- **Side effects on `BecomeLeader` (`server/src/shard.rs`)**:
  - Updates role to `NodeRole::Matchmaster` (propagated to multicast discovery via shared `Arc<RwLock<ClusterNodeInfo>>`).
  - Resets `TotalOrderSequencer` with `next_seq = holdback.last_delivered_seq() + 1` so sequence numbers continue monotonically across leadership changes.
  - Checks `membership.crashed_primary_nodes()` and runs `handle_worker_crash` for any orphaned regions (e.g., regions owned by the crashed former Matchmaster), or recomputes backups and broadcasts `TopologyUpdate`.
  - Triggers automatic region rebalancing (`rebalance_needed = true`).
- **Higher-ID rejoin**: When a restarted node with `my_id > leader_id` receives a `TopologyUpdate` from a lower-ID leader, it first syncs topology and `last_committed_event_seq`, then immediately starts a Bully election to reclaim Matchmaster cleanly.
- **Loop guard**: If an already-excluded Byzantine node keeps sending `Coordinator` while the honest node is already Matchmaster, it is ignored so no election loop occurs.

### 5.3 Sequencer-Based Reliable Total-Order Multicast (`matchmaster/src/sequencer.rs`)

*Lectures: `05 Logical time extended`, `10 multicast`.*

Used for game-critical global events (`GameEvent`): `TankEliminated`, `PowerUpSpawned`, `PowerUpCollected`, `MatchStateChanged`.

- **Event identification**: Every proposed event carries a globally unique `EventId { origin_node, local_seq }`.
- **Proposal path**:
  - Simulation ticks collect events into `world.take_pending_events()`.
  - Workers send `ProposeEvent { event_id, event }` over TCP to the Matchmaster.
  - If the proposing node is the Matchmaster (or standalone with no leader), it sequences the event directly.
- **Sequencer (`TotalOrderSequencer`, Matchmaster side)**:
  - Maintains monotonic global sequence number `next_seq` (`s_g`, starting at `1`).
  - **Idempotency**: Maps `seen_event_ids: HashMap<EventId, u64>` so duplicate proposals return the original `SequencedEvent` without burning a new sequence slot.
  - **History buffer**: Stores `history: BTreeMap<u64, SequencedEvent>` to serve `EventNack { missing_from_seq, worker_id }` catch-up requests.
  - **Reliable delivery**: Tracks `pending_acks: BTreeMap<u64, PendingAck>` per alive worker. Workers reply `EventAck { seq, worker_id }`. Every `200 ms` (`ACK_RETRANSMIT_INTERVAL_MS`), unacknowledged events are resent (`due_retransmissions`). Crashed workers are removed via `remove_worker` so they cannot stall retransmissions.
- **Hold-Back Queue (`EventHoldbackQueue`, Worker side)**:
  - Tracks `next_expected_seq` (`r_g + 1`, starting at `1`) and buffers out-of-order events in `holdback: BTreeMap<u64, SequencedEvent>`.
  - `event.seq < next_expected_seq`: duplicate → dropped.
  - `event.seq > next_expected_seq`: gap detected → buffered in `holdback`; worker sends `EventNack { missing_from_seq: next_expected_seq }` to the Matchmaster.
  - `event.seq == next_expected_seq`: drains all contiguous ready events from `holdback`, appends to `committed`, and applies them to `World::apply_game_event` in identical order on every node.
- **Restart watermark sync**: `TopologyUpdate` carries `last_committed_event_seq`. Restarted nodes call `holdback.advance_delivered_to(last_committed_event_seq)` before reclaiming leadership so they never reuse already-committed sequence numbers.

### 5.4 Replication, Checkpointing, and Failover (`matchmaster/src/topology.rs`, `matchmaster/src/checkpoint.rs`)

*Lectures: `13 replication`, `14 Fault Tolerance`.*

- **Primary-backup assignment (`ClusterMembership::recompute_backups`)**:
  - Every active region has a `primary: NodeId` and an optional `backup: Option<NodeId>`.
  - Backup selection sorts alive candidates (`id != primary`) by `(owned_region_count, !is_adjacent, id)`:
    1. Idle **Standby** nodes (`0` owned regions) are chosen first so hot backups receive live checkpoints and take over immediately on a single crash.
    2. Ties prefer spatially adjacent neighbor nodes, then lowest `NodeId`.
- **Periodic state checkpointing**:
  - Every `1000 ms` (`CHECKPOINT_INTERVAL_MS`), each shard builds a compact `RegionCheckpoint` per owned region containing: `region_id`, `tick`, authoritative `tanks`, `bullets`, `client_routes: Vec<(u32, SocketAddr)>`, and `last_committed_event_seq`.
  - Sent over TCP (`StateCheckpoint`) to `membership.backup_for(region_id)` and stored in `CheckpointStore` (latest overwrites previous).
- **Crash recovery (`reassign_failed_node` + `handle_region_takeover`)**:
  - Marks crashed node dead and increments `topology_epoch`.
  - For each orphaned region, compares the designated backup's current load against the least-loaded alive node (dynamically updating a `load_map` per reassigned region so multiple orphaned regions spread evenly across surviving nodes).
  - Matchmaster sends `TakeoverRegion { region, crashed_node }` to the new primary (or executes it locally).
  - New primary adds the region to `owned_regions`, imports tanks and bullets from its `CheckpointStore`, registers `pending_clients`, sends UDP `RedirectShard` to all recovered client addresses, and replays any committed total-order events strictly newer than `cp.last_committed_event_seq` (`holdback.committed_after`).
  - Matchmaster broadcasts `TopologyUpdate` (and pushes updated `Packet::RegionLayout` to connected clients).
- **Epoch monotonicity (`topology_epoch`)**:
  - `apply_topology_update` rejects any `TopologyUpdate` with `topology_epoch < self.topology_epoch`, preventing a restarted node at epoch `0` from overwriting live cluster topology.
  - On applying a valid `TopologyUpdate`, a node reconciles `owned_regions` against the committed assignment list, relinquishing any former region already taken over by another server.

### 5.5 Byzantine Coordinator Fault Detection (`matchmaster/src/byzantine.rs`)

*Lecture: `14 Fault Tolerance` (Byzantine Faults & Authenticated Evidence).*

Uses a dual-layer cryptographic detection scheme built on **Ed25519** (`ed25519-dalek`) and **SHA-256** (`sha2`).

- **Node identity**: Each node generates an Ed25519 keypair (`NodeIdentity::generate`) at startup and advertises its 32-byte public `verifying_key` in `ClusterNodeInfo` (`Hello` / discovery).
- **Layer 1 — Signed Leader Receipts**:
  - For every `SequencedEvent`, the Matchmaster computes `payload_digest = SHA-256(serialize_event_canonical(event))` and signs `(seq, event_id, leader_id, payload_digest)` into a `SignedEventReceipt`.
  - Workers verify receipt metadata, SHA-256 digest, and Ed25519 signature (`verify_event_receipt`) before acknowledging.
  - Failures (`InvalidSignature` or `DigestMismatch`) produce `ByzantineProof::InvalidReceipt { event, receipt }`.
- **Layer 2 — Peer Receipt Cross-Checking (Equivocation Detection)**:
  - When a worker has at least one other non-excluded peer worker connected, it does **not** apply the event immediately. Instead, it signs a `PeerReceiptCrossCheck { receipt, witness_id, witness_signature }`, broadcasts it to peer workers, and buffers the event in `pending_cross_checks`.
  - On receiving a peer's cross-check, each worker verifies both the witness signature and the leader receipt signature (`verify_cross_check`), then checks the leader receipt against `ByzantineDetector`:
    - **Equivocation**: Same `(leader_id, leader_key, seq)` with a different `payload_digest`.
    - **Contradictory sequence**: Same `(leader_id, leader_key, event_id)` assigned to a different `seq`.
    - Either violation yields a self-verifying `ByzantineProof::Equivocation { receipt_a, receipt_b }`.
  - Once at least one peer witness confirms the exact same `payload_digest`, the buffered event is released into `EventHoldbackQueue` and applied. (In single-worker clusters with no peer witness, the worker applies immediately after Layer 1.)
- **Keypair scoping on restart**: Receipts in `ByzantineDetector` are keyed by `(leader_id, leader_public_key, ...)`, so an honest node restarting with a fresh keypair does not falsely trigger equivocation against pre-restart receipts, while any equivocation under the same keypair is caught and proven.
- **Accusation & automatic replacement**:
  - The detecting worker signs and broadcasts `ShardMeshMessage::ByzantineAccusation { accused_leader, kind, proof, accuser_id, accuser_signature }`.
  - Every receiving node independently verifies the accuser signature **and** the cryptographic proof (`verify_accusation`) — unverified accusations are dropped so a malicious worker cannot frame an honest leader.
  - On valid proof, nodes mark `accused_leader` excluded (`excluded_leaders`), drop its pending cross-checks, mark it crashed, and trigger a Bully election excluding that `NodeId`.

---

## 6. Dynamic Region Management and Load Balancing

*Files: `matchmaster/src/topology.rs`, `server/src/shard.rs`, `server/src/admin.rs`.*

### Live Region Migrations (`split`, `merge`, `move`)

All three operations are validated and coordinated by the Matchmaster with one migration in flight at a time (`pending_migration`):

1. **Plan & Order**:
   - `split <region_id> <x|y> [coord|mid] [node_id]`: Splits `region.bounds` via `Rect::split_along` (defaulting `coord` to midpoint). Rejects splits where either half is smaller than `2 * HANDOFF_HALF_WIDTH = 480.0` so handoff hysteresis bands remain valid.
     - If `node_id` is omitted, `least_loaded_split_target` chooses an idle **Standby** node (`0` regions) first, otherwise the least-loaded alive server (preferring `id != source_node` on ties).
   - `merge <region_id_1> <region_id_2>`: Uses `Rect::merge_with` to ensure both regions share an exact full horizontal or vertical edge (no L-shaped gaps). Absorbs `region_id_2` into `region_id_1`.
   - `move <region_id> <node_id>`: Migrates an entire region wholesale to another alive node.
   - Matchmaster sends `RegionMigrationOrder { op, epoch }` to the source primary (or executes locally if it is the source).
2. **Transfer & Client Redirection**:
   - For cross-node transfers, the source extracts affected tanks (`TankTransferState`), drains bullets inside the migrated rectangle (`drain_bullets_in_rect`), redirects affected clients via `Packet::RedirectShard` + `Packet::RegionLayout`, and sends TCP `RegionTransfer { region, tanks, bullets, client_routes, epoch }` to the target.
   - For same-node `Split` or `Merge`, ownership updates locally and clients receive `Packet::AssignTank` without self-redirect.
3. **Commit & Broadcast**:
   - Target imports entities, updates `owned_regions`, and sends `RegionTransferAck { region_id, new_owner, epoch }` to the Matchmaster.
   - Matchmaster commits the plan (`commit_split` / `commit_merge` / `commit_move`), advances `topology_epoch`, recomputes backups, and broadcasts `TopologyUpdate` + `Packet::RegionLayout` to all shards and clients.
   - Stale `pending_migration` entries are cleared if a participating node crashes or the Matchmaster is demoted.

### Automatic Even Region-Count Load Balancing

- **Invariant**: Across all alive servers, region counts converge to `max_load - min_load <= 1` (each alive server holds `floor(R / S)` or `ceil(R / S)` regions).
- **Standby behavior**: When `servers > regions` (e.g., 3 servers for 2 regions → `[1, 1, 0]`), excess servers automatically stay in **Standby (`0` regions)** acting as hot checkpoint backups and redirecting any direct UDP clients to an active shard (`redirect_if_standby`).
- **Planner (`ClusterMembership::next_rebalance_move`)**:
  - Finds the least-loaded alive server (`min_node`) and most-loaded alive server (`max_node`).
  - If `max_load >= min_load + 2`, returns a `MovePlan` from `max_node` to `min_node`.
  - If `max_node` currently holds `min_node.initial_region`, that region is moved first (restoring a restarted server's original region); otherwise the highest `RegionId` on `max_node` is moved.
- **Triggers (`ShardServer::maybe_auto_rebalance`)**:
  - Activated (`rebalance_needed = true`) on peer join (`PeerConnected` when `peer_id < my_id`), Matchmaster promotion (`BecomeLeader`), and worker crash failover (`handle_worker_crash`).
  - Chains multi-step moves (e.g., `[4, 0] -> [3, 1] -> [2, 2]`) across `RegionTransfer` and `RegionTransferAck` until `next_rebalance_move()` returns `None`, then clears `rebalance_needed = false`.
  - Manual operator `move` commands do not set `rebalance_needed`, so intentional manual drains are not immediately reversed.

### Matchmaster Operator Console (`server/src/admin.rs`)

A dedicated OS thread (`spawn_stdin_reader`) reads stdin lines into an unbounded Tokio channel so interactive input never blocks the `30 Hz` simulation loop. Non-Matchmaster nodes reject migration commands with a message naming the current leader.

| Command | Effect |
| --- | --- |
| `status` | Prints node role, Matchmaster ID, `topology_epoch`, active regions with bounds/primary/backup/tank counts, and Standby nodes. |
| `split <region_id> <x\|y> [coord\|mid] [node_id]` | Live-splits a region along X or Y onto a Standby, least-loaded, or explicit target node. |
| `merge <region_id_1> <region_id_2>` | Live-merges two edge-adjacent regions into `region_id_1`. |
| `move <region_id> <node_id>` | Live-moves a region wholesale to `node_id`. |
| `help` / `?` | Prints command summary. |

---

## 7. Authoritative Simulation (`simulation`)

- **Arena (`simulation/src/map.rs`, `simulation/src/config.rs`)**:
  - `2000 x 1400` symmetric arena with `36.0` px perimeter walls, mirrored cover walls, and circular rocks.
  - The central handoff band `x ∈ [760, 1240]` is guaranteed obstacle-free.
  - 4 balanced spawn points (2 in Region 1, 2 in Region 2).
- **Tank Kinematics & Combat (`simulation/src/tank.rs`, `simulation/src/physics.rs`)**:
  - Forward speed `240`, reverse speed `180`, acceleration `1100`, deceleration `1500`, hull turn speed `6.5 rad/s`, collision radius `22.0`, 3-iteration circle-vs-rect and circle-vs-circle solver.
  - Gear hysteresis prevents 180° hull spin when reversing.
  - Bullets: speed `750`, radius `5.0`, lifetime `2.0 s`, fire cooldown `0.2 s`, damage `34` HP (max HP `100` → 3 hits to eliminate), `2.0 s` respawn delay.
  - Eliminations emit `GameEvent::TankEliminated` (incrementing scores across all shards via total-order multicast).
- **Power-Ups (`simulation/src/world.rs`, `simulation/src/map.rs`)**:
  - 4 slots: 2 × `SpeedBoost` (`1.45x` speed for `6 s`), 1 × `Repair` (`+50` HP), 1 × `RapidFire` (`0.5x` cooldown for `6 s`).
  - Reachable spawn positions are precomputed via BFS flood-fill on a `20.0` px grid starting from the spawn point with `CLEARANCE_RADIUS = 30.0` and `MIN_SPAWN_SEPARATION = 140.0`.
  - When collected, `GameEvent::PowerUpCollected` is totally ordered across all shards and schedules a `15.0 s` respawn timer. Only the Matchmaster emits `GameEvent::PowerUpSpawned` (using deterministic PRNG seeded at startup and synced to joining nodes via `TopologyUpdate.powerups`), keeping power-up positions identical on all shards.

---

## 8. Client and Cluster Debug Visualizer

### Game Client (`client`)

- **Fixed World-Space FOV (`client/src/camera.rs`)**:
  - Renders a constant `1280 x 720` world-space viewport centered and aspect-preserved via letterboxing (`Camera2D::viewport`), regardless of window size or monitor aspect ratio. Ensures symmetric visibility with the server's `GHOST_VISIBILITY_MARGIN = 640.0`.
  - Clamps camera smoothly inside arena bounds with exponential damping (`FOLLOW_SHARPNESS = 8.0`).
  - `project_screen_to_world` maps cursor coordinates accurately inside the letterboxed viewport for aiming.
- **Smooth Interpolation (`client/src/state.rs`)**:
  - Decouples rendering FPS from the `30 Hz` server snapshot rate.
  - `RenderTank` interpolates position and shortest-angle wrapped hull/turret angles from its currently rendered pose toward the latest target pose (snapping immediately on teleports `> 200` px such as respawns).
  - During `RedirectShard` transitions, tanks briefly extrapolate along velocity (capped at `0.08 s`, wall-checked) without rewinding tick timestamps.
  - `RenderBullet` extrapolates along velocity (capped at `0.06 s`) stopping before obstacle overlap.
- **Dynamic N-Region Rendering (`client/src/render.rs`)**:
  - Draws live region boundaries and tinted handoff zones dynamically from the latest monotonic `Packet::RegionLayout`.
- **Controls**: `WASD` / Arrow keys to drive, mouse to aim, `LMB` / `Space` to fire, `Esc` to quit.

### Cluster Debug Visualizer (`debug`)

- **Passive observation (`debug/src/net.rs`, `debug/src/state.rs`)**:
  - Discovers servers via multicast (plus optional CLI seed addresses) and sends `Packet::DebugSubscribe` every `0.5 s` to every discovered shard UDP endpoint.
  - Shards respond with `Packet::DebugShardSnap` at `30 Hz` without spawning a tank or affecting gameplay.
  - Marks a shard `STALE` if silent for `> 1.5 s`; prefers the highest `topology_epoch` assignment list when rendering regions.
- **Display & Hotkeys (`debug/src/render.rs`, `debug/src/main.rs`)**:
  - Left: full `2000 x 1400` arena showing all N regions, tinted handoff bands, outer ghost bounds, authoritative tanks/bullets, ghost overlays, power-ups, and obstacles.
  - Right: live cluster telemetry panel (Matchmaster ID, epoch, shard count, Standby list, total tanks/bullets, committed `seq`, excluded Byzantine leaders, and per-node status cards).
  - Hotkeys: `G` toggle ghosts, `Z` toggle zones, `H` toggle telemetry panel, `1–9` focus a specific shard, `0` show all shards, `Esc` quit.

---

## 9. Wire Protocol Summary (`protocol/src/lib.rs`)

### Client & Debug UDP (`Packet`)

| Variant | Direction | Purpose |
| --- | --- | --- |
| `Join { name }` | Client → Shard | Register a new player tank with sanitized display name. |
| `Input(InputFrame)` | Client → Shard | `30 Hz` movement vector, aim world coordinate, shoot flag, and `seq`. |
| `AssignTank { tank_id, region_id }` | Shard → Client | Confirm tank ID and current authoritative region. |
| `ServerSnap(ServerSnapshot)` | Shard → Client | `30 Hz` authoritative + ghost tanks, bullets, impacts, power-ups, scores, tick. |
| `RedirectShard { tank_id, new_udp_addr, region_id }` | Shard → Client | Seamless handoff/migration/standby redirect to another shard's UDP endpoint. |
| `ResumeTank { tank_id, name }` | Client → Shard | Claim transferred tank on the destination shard after redirect. |
| `RegionLayout { epoch, regions }` | Shard → Client | Broadcast updated N-region 2D tiling on topology changes. |
| `DebugSubscribe` | Debug → Shard | Passive observer keepalive (never spawns a tank). |
| `DebugShardSnap(DebugShardSnapshot)` | Shard → Debug | Full per-shard telemetry and authoritative/ghost entity lists. |

### Multicast Discovery UDP (`DiscoveryPacket`)

- `Announce(ClusterNodeInfo)` — Periodic server presence advertisement (`1000 ms`).
- `Probe { requester }` — Client or server requesting current cluster directory.
- `Response { nodes }` — Unicast directory reply listing known servers.

### Inter-Server TCP (`ShardMeshMessage`)

| Category | Messages |
| --- | --- |
| Connection | `Hello(ClusterNodeInfo)` |
| Spatial sharding | `GhostSync`, `HandoffTransfer`, `HandoffAck`, `BulletTransfer` |
| Failure detection | `HeartbeatPing`, `HeartbeatPong` |
| Replication & failover | `StateCheckpoint`, `TopologyUpdate`, `TakeoverRegion` |
| Live region migration | `RegionMigrationOrder`, `RegionTransfer`, `RegionTransferAck` |
| Bully election | `Election`, `Answer`, `Coordinator` |
| Total-order multicast | `ProposeEvent`, `OrderedEvent`, `EventAck`, `EventNack` |
| Byzantine detection | `ReceiptCrossCheck`, `ByzantineAccusation` |

---

## 10. Running, CLI Reference, and Testing

### Build and Verification

```powershell
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo build --release --workspace
```

The workspace test suite contains **83 unit and async integration tests** across all 6 crates (using ephemeral `127.0.0.1:0` sockets and isolated multicast ports) covering serialization, deterministic physics, flood-fill power-up spawning, 2D ghost/handoff geometry, bridge-ghost handoff races, multicast discovery, heartbeat crash failover, Bully election & rejoin, total-order sequencing & NACK/ACK recovery, Byzantine equivocation/tampering proof & replacement, live `split`/`merge`/`move` migrations, automatic region-count rebalancing, client camera/interpolation, and debug telemetry aggregation.

### CLI Options

- **Server (`server`)**:
  ```powershell
  .\target\release\server.exe --id 1 --sector a --udp 0.0.0.0:25565 --tcp 0.0.0.0:26565
  .\target\release\server.exe --id 2 --sector b --udp 0.0.0.0:25566 --tcp 0.0.0.0:26566
  .\target\release\server.exe --id 3 --standby  --udp 0.0.0.0:25567 --tcp 0.0.0.0:26567
  ```
  Flags: `--id <u64>`, `--sector`/`--region <a|b|standby|id>`, `--standby`, `--udp <addr>`, `--tcp <addr>`, `--multicast <ip:port>`, `--advertise-ip <ip>`, `--matchmaster`.
- **Client (`client`)**:
  ```powershell
  .\target\release\client.exe [server_ip[:port]] [--name <PlayerName>]
  ```
- **Debug Visualizer (`debug`)**:
  ```powershell
  .\target\release\debug.exe [seed_ip[:port] ...]
  ```
