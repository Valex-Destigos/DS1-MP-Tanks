//! MP Tanks client entry point.

mod camera;
mod config;
mod input;
mod net;
mod render;
mod state;

use crate::camera::ViewportCamera;
use crate::config::view;
use crate::input::InputSampler;
use crate::net::NetworkClient;
use crate::state::ClientState;
use macroquad::prelude::*;
use simulation::config::arena;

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
    let mut state = ClientState::new();
    let mut camera = ViewportCamera::new(arena::SPAWN_POS);
    let mut input = InputSampler::new();
    let server_addr = config::net::resolve_server_addr();
    let mut network =
        NetworkClient::connect(&server_addr).expect("Failed to initialize UDP client socket.");

    loop {
        let dt = get_frame_time().min(view::MAX_DT);

        let cmd = input.sample(&camera);
        if cmd.quit_requested {
            break;
        }

        network.poll_packets(&mut state);
        network.send_input_if_due(dt, cmd.frame);

        state.update_local_aim(cmd.aim_world);
        camera.follow(state.focus_pos(), dt);

        render::render_frame(&state, &camera, cmd.aim_world);

        next_frame().await;
    }
}
