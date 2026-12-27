//! Persistent inter-server TCP ShardMesh using length-delimited framing (`tokio-util`).

use futures_util::{SinkExt, StreamExt};
use protocol::{ClusterNodeInfo, NodeId, ShardMeshMessage};
use std::collections::{HashMap, HashSet};
use std::io;
use std::net::SocketAddr;
use std::sync::Arc;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{RwLock, mpsc};
use tokio_util::bytes::Bytes;
use tokio_util::codec::{Framed, LengthDelimitedCodec};

/// Event delivered from the TCP ShardMesh transport to the shard server loop.
#[derive(Debug)]
pub enum MeshEvent {
    PeerConnected(ClusterNodeInfo),
    Message {
        from: NodeId,
        msg: Box<ShardMeshMessage>,
    },
    PeerDisconnected(NodeId),
}

struct PeerConn {
    info: ClusterNodeInfo,
    tx: mpsc::UnboundedSender<ShardMeshMessage>,
    conn_id: u64,
}

#[derive(Default)]
struct MeshState {
    peers: HashMap<NodeId, PeerConn>,
    connecting: HashSet<NodeId>,
    next_conn_id: u64,
}

/// Cloneable handle for sending messages across established TCP ShardMesh links.
#[derive(Clone)]
pub struct ShardMeshHandle {
    self_info: Arc<RwLock<ClusterNodeInfo>>,
    state: Arc<RwLock<MeshState>>,
    event_tx: mpsc::UnboundedSender<MeshEvent>,
}

impl ShardMeshHandle {
    /// Starts a TCP listener for the ShardMesh and returns the handle plus inbound event stream.
    pub async fn bind(
        tcp_bind_addr: SocketAddr,
        self_info: Arc<RwLock<ClusterNodeInfo>>,
    ) -> io::Result<(Self, SocketAddr, mpsc::UnboundedReceiver<MeshEvent>)> {
        let listener = TcpListener::bind(tcp_bind_addr).await?;
        let local_addr = listener.local_addr()?;
        let (event_tx, event_rx) = mpsc::unbounded_channel();

        let handle = Self {
            self_info,
            state: Arc::new(RwLock::new(MeshState::default())),
            event_tx,
        };

        let accept_handle = handle.clone();
        tokio::spawn(async move {
            loop {
                match listener.accept().await {
                    Ok((stream, _)) => {
                        let h = accept_handle.clone();
                        tokio::spawn(async move {
                            if let Err(err) = h.handle_connection(stream, None).await {
                                eprintln!("ShardMesh inbound connection error: {err}");
                            }
                        });
                    }
                    Err(err) => {
                        eprintln!("ShardMesh accept error: {err}");
                    }
                }
            }
        });

        Ok((handle, local_addr, event_rx))
    }

    /// Ensures a persistent TCP connection exists to `peer_info`.
    pub async fn ensure_connected(&self, peer_info: ClusterNodeInfo) {
        let my_id = self.self_info.read().await.node_id;
        if peer_info.node_id == my_id {
            return;
        }

        {
            let mut state = self.state.write().await;
            if state.peers.contains_key(&peer_info.node_id)
                || state.connecting.contains(&peer_info.node_id)
            {
                return;
            }
            state.connecting.insert(peer_info.node_id);
        }

        let handle = self.clone();
        let target_id = peer_info.node_id;
        let tcp_addr = peer_info.tcp_addr;
        tokio::spawn(async move {
            match TcpStream::connect(tcp_addr).await {
                Ok(stream) => {
                    if let Err(err) = handle.handle_connection(stream, Some(target_id)).await {
                        eprintln!(
                            "ShardMesh outbound connection to node #{target_id} ended: {err}"
                        );
                    }
                }
                Err(err) => {
                    eprintln!(
                        "Failed to connect ShardMesh to node #{target_id} at {tcp_addr}: {err}"
                    );
                }
            }
            handle.state.write().await.connecting.remove(&target_id);
        });
    }

    /// Sends a message to a specific connected peer node. Returns `true` if queued.
    pub async fn send_to_node(&self, node_id: NodeId, msg: ShardMeshMessage) -> bool {
        let tx = self
            .state
            .read()
            .await
            .peers
            .get(&node_id)
            .map(|p| p.tx.clone());
        match tx {
            Some(tx) => tx.send(msg).is_ok(),
            None => false,
        }
    }

    /// Broadcasts a message to every currently connected peer node.
    #[allow(dead_code)]
    pub async fn broadcast(&self, msg: &ShardMeshMessage) {
        let senders: Vec<mpsc::UnboundedSender<ShardMeshMessage>> = self
            .state
            .read()
            .await
            .peers
            .values()
            .map(|p| p.tx.clone())
            .collect();
        for tx in senders {
            let _ = tx.send(msg.clone());
        }
    }

    /// Returns snapshots of all currently connected peer nodes.
    pub async fn connected_peers(&self) -> Vec<ClusterNodeInfo> {
        self.state
            .read()
            .await
            .peers
            .values()
            .map(|p| p.info.clone())
            .collect()
    }

    async fn handle_connection(
        &self,
        stream: TcpStream,
        expected_peer: Option<NodeId>,
    ) -> io::Result<()> {
        let _ = stream.set_nodelay(true);
        let mut framed = Framed::new(stream, LengthDelimitedCodec::new());

        // Exchange `Hello` so both sides learn each other's NodeId and advertised endpoints.
        let my_info = self.self_info.read().await.clone();
        let hello_bytes =
            protocol::serialize_mesh_message(&ShardMeshMessage::Hello(my_info.clone()))
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        framed.send(Bytes::from(hello_bytes)).await?;

        let peer_info = match framed.next().await {
            Some(Ok(bytes)) => match protocol::deserialize_mesh_message(&bytes) {
                Ok(ShardMeshMessage::Hello(info)) => info,
                Ok(other) => {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!("expected Hello, got {other:?}"),
                    ));
                }
                Err(err) => return Err(io::Error::new(io::ErrorKind::InvalidData, err)),
            },
            Some(Err(err)) => return Err(err),
            None => {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "peer closed before Hello",
                ));
            }
        };

        if let Some(expected) = expected_peer
            && peer_info.node_id != expected
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("expected node #{expected}, got #{}", peer_info.node_id),
            ));
        }
        if peer_info.node_id == my_info.node_id {
            return Ok(());
        }

        let peer_id = peer_info.node_id;
        let (out_tx, mut out_rx) = mpsc::unbounded_channel();

        let conn_id = {
            let mut state = self.state.write().await;
            state.connecting.remove(&peer_id);
            state.next_conn_id += 1;
            let id = state.next_conn_id;
            state.peers.insert(
                peer_id,
                PeerConn {
                    info: peer_info.clone(),
                    tx: out_tx,
                    conn_id: id,
                },
            );
            id
        };

        let _ = self.event_tx.send(MeshEvent::PeerConnected(peer_info));

        let (mut sink, mut stream) = framed.split();
        let writer = tokio::spawn(async move {
            while let Some(msg) = out_rx.recv().await {
                let Ok(bytes) = protocol::serialize_mesh_message(&msg) else {
                    continue;
                };
                if sink.send(Bytes::from(bytes)).await.is_err() {
                    break;
                }
            }
        });

        while let Some(frame_res) = stream.next().await {
            match frame_res {
                Ok(bytes) => {
                    if let Ok(msg) = protocol::deserialize_mesh_message(&bytes) {
                        let _ = self.event_tx.send(MeshEvent::Message {
                            from: peer_id,
                            msg: Box::new(msg),
                        });
                    }
                }
                Err(_) => break,
            }
        }

        writer.abort();

        // Only remove from peers map and emit disconnect if this is still the active connection.
        let removed = {
            let mut state = self.state.write().await;
            if state
                .peers
                .get(&peer_id)
                .is_some_and(|p| p.conn_id == conn_id)
            {
                state.peers.remove(&peer_id);
                true
            } else {
                false
            }
        };
        if removed {
            let _ = self.event_tx.send(MeshEvent::PeerDisconnected(peer_id));
        }

        Ok(())
    }
}
