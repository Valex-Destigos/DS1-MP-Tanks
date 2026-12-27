//! MP Tanks client entry point.

mod camera;
mod config;
mod discovery;
mod input;
mod net;
mod render;
mod state;

use crate::camera::ViewportCamera;
use crate::config::{net as net_cfg, view};
use crate::input::InputSampler;
use crate::net::NetworkClient;
use crate::state::ClientState;
use macroquad::prelude::*;
use simulation::config::arena;
use std::time::Duration;

fn resolve_server_addr(cfg: &net_cfg::ClientConfig) -> (String, Option<protocol::RegionId>) {
    if let Some(explicit) = &cfg.server_addr {
        return (explicit.clone(), None);
    }

    let mcast = net_cfg::default_multicast_addr();
    let timeout = Duration::from_millis(net_cfg::DISCOVERY_TIMEOUT_MS);
    match discovery::discover_shards(mcast, timeout) {
        Ok(nodes) => {
            if let Some(chosen) = discovery::select_initial_shard(&nodes) {
                println!(
                    "Discovered {} shard(s); connecting to node #{} (region #{}) at {}",
                    nodes.len(),
                    chosen.node_id,
                    chosen.initial_region,
                    chosen.udp_addr
                );
                let initial = (chosen.initial_region != 0).then_some(chosen.initial_region);
                return (chosen.udp_addr.to_string(), initial);
            }
            eprintln!(
                "No shards responded on multicast {mcast}; falling back to {}",
                net_cfg::SERVER_ADDR
            );
        }
        Err(err) => {
            eprintln!(
                "Multicast discovery failed ({err}); falling back to {}",
                net_cfg::SERVER_ADDR
            );
        }
    }
    (net_cfg::SERVER_ADDR.to_owned(), None)
}

fn window_conf() -> Conf {
    Conf {
        window_title: view::WINDOW_TITLE.to_owned(),
        window_width: view::WINDOW_WIDTH,
        window_height: view::WINDOW_HEIGHT,
        window_resizable: true,
        sample_count: view::MSAA_SAMPLES,
        ..Default::default()
    }
}

#[macroquad::main(window_conf)]
async fn main() {
    let client_cfg = net_cfg::ClientConfig::from_env();
    let mut state = ClientState::new();
    let mut camera = ViewportCamera::new(arena::SPAWN_POS);
    let mut input = InputSampler::new();
    let (server_addr, initial_region) = resolve_server_addr(&client_cfg);
    state.current_region = initial_region;
    let mut network = NetworkClient::connect(&server_addr, client_cfg.player_name)
        .expect("Failed to initialize UDP client socket.");

    loop {
        let dt = get_frame_time().min(view::MAX_DT);

        let cmd = input.sample(&camera);
        if cmd.quit_requested {
            break;
        }

        network.poll_packets(&mut state);
        network.retry_join_if_unassigned(dt, &state);
        network.send_input_if_due(dt, cmd.frame);

        state.interpolate(dt);
        state.update_local_aim(cmd.aim_world);
        camera.follow(state.focus_pos(), dt);

        render::render_frame(&state, &camera, cmd.aim_world);

        next_frame().await;
    }
}
