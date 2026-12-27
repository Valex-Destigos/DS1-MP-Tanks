//! MP Tanks Cluster Debug Visualizer (`debug`) entry point.

mod config;
mod net;
mod render;
mod state;

use crate::config::{net as net_cfg, view};
use crate::net::DebugNetwork;
use crate::state::DebugClusterState;
use macroquad::prelude::*;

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

fn handle_hotkeys(state: &mut DebugClusterState) -> bool {
    if is_key_pressed(KeyCode::Escape) {
        return true;
    }
    if is_key_pressed(KeyCode::G) {
        state.options.show_ghosts = !state.options.show_ghosts;
    }
    if is_key_pressed(KeyCode::Z) {
        state.options.show_zones = !state.options.show_zones;
    }
    if is_key_pressed(KeyCode::H) {
        state.options.show_panel = !state.options.show_panel;
    }
    if is_key_pressed(KeyCode::Key0) {
        state.options.focus_node = None;
    }
    let digit_keys = [
        KeyCode::Key1,
        KeyCode::Key2,
        KeyCode::Key3,
        KeyCode::Key4,
        KeyCode::Key5,
        KeyCode::Key6,
        KeyCode::Key7,
        KeyCode::Key8,
        KeyCode::Key9,
    ];
    let ids = state.node_ids();
    for (idx, key) in digit_keys.into_iter().enumerate() {
        if is_key_pressed(key)
            && let Some(&node_id) = ids.get(idx)
        {
            state.options.focus_node = if state.options.focus_node == Some(node_id) {
                None
            } else {
                Some(node_id)
            };
        }
    }
    false
}

#[macroquad::main(window_conf)]
async fn main() {
    let cfg = net_cfg::DebugConfig::from_env();
    let seeds = cfg.resolved_seeds();
    let mcast = net_cfg::default_multicast_addr();
    let mut network =
        DebugNetwork::start(mcast, &seeds).expect("Failed to initialize debug observer sockets");
    let mut state = DebugClusterState::new();

    println!("Cluster Debug Visualizer listening via multicast {mcast} (seeds: {seeds:?})");

    loop {
        let dt = get_frame_time().min(view::MAX_DT);
        if handle_hotkeys(&mut state) {
            break;
        }
        network.poll(dt, &mut state);
        render::render_frame(&state);
        next_frame().await;
    }
}
