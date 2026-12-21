//! MP Tanks shard worker entry point.

mod config;
mod session;
mod shard;

use crate::config::net;
use crate::shard::ShardServer;
use std::io;

#[tokio::main]
async fn main() -> io::Result<()> {
    ShardServer::bind(net::BIND_ADDR).await?.run().await
}
