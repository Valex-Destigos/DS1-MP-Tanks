//! Stateless rendering functions for world entities and HUD overlay.

use crate::camera::ViewportCamera;
use crate::config::{hud, palette, render as draw};
use crate::state::{ClientState, RenderTank};
use macroquad::prelude::*;
use simulation::WorldMap;
use simulation::config::{arena, bullet, tank};
use simulation::physics::Rect as SimRect;

/// Renders the entire frame (world space followed by screen-space HUD).
pub fn render_frame(state: &ClientState, camera: &ViewportCamera, aim_world: Vec2) {
    clear_background(palette::LETTERBOX_BG);

    // --- World Space ---
    camera.apply();
    let view = camera.visible_rect();
    draw_rectangle(view.x, view.y, view.w, view.h, palette::BACKGROUND);

    draw_grid(&view);
    draw_dynamic_regions(&state.regions);
    let drawn_obstacles = draw_obstacles(&state.map, camera);
    draw_powerups(state, camera);
    draw_bullets_and_impacts(state, camera);
    for tank_state in state.tanks.values() {
        let is_local = state.local_tank_id == Some(tank_state.id);
        draw_tank(tank_state, is_local);
    }
    draw_crosshair(aim_world);

    // --- Screen Space (HUD) ---
    set_default_camera();
    draw_hud(state, drawn_obstacles);
}

fn draw_grid(view: &Rect) {
    let spacing = arena::GRID_SPACING;
    let x_start = (view.x / spacing).floor() * spacing;
    let y_start = (view.y / spacing).floor() * spacing;

    let mut x = x_start;
    while x <= view.right() {
        draw_line(
            x,
            view.y,
            x,
            view.bottom(),
            draw::GRID_LINE_WIDTH,
            palette::GRID_LINE,
        );
        x += spacing;
    }

    let mut y = y_start;
    while y <= view.bottom() {
        draw_line(
            view.x,
            y,
            view.right(),
            y,
            draw::GRID_LINE_WIDTH,
            palette::GRID_LINE,
        );
        y += spacing;
    }
}

fn draw_obstacles(map: &WorldMap, camera: &ViewportCamera) -> usize {
    let view = camera.visible_rect();
    let sim_view = SimRect::new(view.x, view.y, view.w, view.h);
    let mut drawn = 0;

    for wall in &map.walls {
        if wall.overlaps(&sim_view) {
            draw_rectangle(wall.x, wall.y, wall.w, wall.h, palette::WALL_FILL);
            draw_rectangle_lines(
                wall.x,
                wall.y,
                wall.w,
                wall.h,
                draw::OBSTACLE_OUTLINE_WIDTH,
                palette::WALL_OUTLINE,
            );
            drawn += 1;
        }
    }

    for rock in &map.rocks {
        if camera.is_circle_visible(rock.pos, rock.radius) {
            draw_circle(rock.pos.x, rock.pos.y, rock.radius, palette::ROCK_FILL);
            draw_circle_lines(
                rock.pos.x,
                rock.pos.y,
                rock.radius,
                draw::OBSTACLE_OUTLINE_WIDTH,
                palette::ROCK_OUTLINE,
            );
            drawn += 1;
        }
    }

    drawn
}

fn draw_powerups(state: &ClientState, camera: &ViewportCamera) {
    use protocol::PowerUpKind;
    use simulation::config::powerup;

    for pu in &state.powerups {
        if !camera.is_circle_visible(pu.position, powerup::RADIUS) {
            continue;
        }
        let (fill, label) = match pu.kind {
            PowerUpKind::SpeedBoost => (Color::from_rgba(64, 196, 255, 220), "S"),
            PowerUpKind::RapidFire => (Color::from_rgba(255, 168, 52, 220), "R"),
            PowerUpKind::Repair => (Color::from_rgba(88, 224, 118, 220), "+"),
        };
        draw_circle(pu.position.x, pu.position.y, powerup::RADIUS, fill);
        draw_circle_lines(pu.position.x, pu.position.y, powerup::RADIUS, 2.0, WHITE);
        draw_text(label, pu.position.x - 5.0, pu.position.y + 6.0, 20.0, BLACK);
    }
}

fn draw_bullets_and_impacts(state: &ClientState, camera: &ViewportCamera) {
    for b in &state.bullets {
        if camera.is_circle_visible(b.pos, bullet::RADIUS) {
            draw_circle(b.pos.x, b.pos.y, bullet::RADIUS, palette::BULLET);
        }
    }

    for impact in &state.impacts {
        let life_ratio = (impact.ttl / bullet::IMPACT_LIFETIME).clamp(0.0, 1.0);
        let radius = draw::IMPACT_BASE_RADIUS + (1.0 - life_ratio) * draw::IMPACT_EXPAND_RADIUS;
        let color = Color::new(
            draw::IMPACT_COLOR_R,
            draw::IMPACT_COLOR_G,
            draw::IMPACT_COLOR_B,
            life_ratio * draw::IMPACT_MAX_ALPHA,
        );
        draw_circle(impact.position.x, impact.position.y, radius, color);
    }
}

fn draw_dynamic_regions(regions: &[protocol::Region]) {
    let left_wall = arena::BORDER_THICKNESS;
    let right_wall = arena::SIZE.x - arena::BORDER_THICKNESS;
    let top_wall = arena::BORDER_THICKNESS;
    let bottom_wall = arena::SIZE.y - arena::BORDER_THICKNESS;
    let half = arena::HANDOFF_HALF_WIDTH;
    const EDGE_EPS: f32 = 1.0;

    // 1. Draw translucent crossover bands along every interior vertical and horizontal split edge.
    for region in regions {
        let b = region.bounds;
        if b.max_x() < arena::SIZE.x - EDGE_EPS {
            let split_x = b.max_x();
            let y0 = b.min_y().max(top_wall);
            let y1 = b.max_y().min(bottom_wall);
            let band_x0 = (split_x - half).max(left_wall);
            let band_x1 = (split_x + half).min(right_wall);
            draw_rectangle(
                band_x0,
                y0,
                (band_x1 - band_x0).max(0.0),
                (y1 - y0).max(0.0),
                palette::OVERLAP_ZONE_FILL,
            );
        }
        if b.max_y() < arena::SIZE.y - EDGE_EPS {
            let split_y = b.max_y();
            let x0 = b.min_x().max(left_wall);
            let x1 = b.max_x().min(right_wall);
            let band_y0 = (split_y - half).max(top_wall);
            let band_y1 = (split_y + half).min(bottom_wall);
            draw_rectangle(
                x0,
                band_y0,
                (x1 - x0).max(0.0),
                (band_y1 - band_y0).max(0.0),
                palette::OVERLAP_ZONE_FILL,
            );
        }
    }

    // 2. Draw dashed hysteresis boundary lines and center split lines on top of bands.
    for region in regions {
        let b = region.bounds;
        if b.max_x() < arena::SIZE.x - EDGE_EPS {
            let split_x = b.max_x();
            let y0 = b.min_y().max(top_wall);
            let y1 = b.max_y().min(bottom_wall);
            let left_edge = (split_x - half).max(left_wall);
            let right_edge = (split_x + half).min(right_wall);
            draw_dashed_vertical(left_edge, y0, y1, palette::OVERLAP_EDGE_LINE);
            draw_dashed_vertical(right_edge, y0, y1, palette::OVERLAP_EDGE_LINE);
            draw_dashed_vertical(split_x, y0, y1, palette::SECTOR_CENTER_LINE);
        }
        if b.max_y() < arena::SIZE.y - EDGE_EPS {
            let split_y = b.max_y();
            let x0 = b.min_x().max(left_wall);
            let x1 = b.max_x().min(right_wall);
            let top_edge = (split_y - half).max(top_wall);
            let bot_edge = (split_y + half).min(bottom_wall);
            draw_dashed_horizontal(top_edge, x0, x1, palette::OVERLAP_EDGE_LINE);
            draw_dashed_horizontal(bot_edge, x0, x1, palette::OVERLAP_EDGE_LINE);
            draw_dashed_horizontal(split_y, x0, x1, palette::SECTOR_CENTER_LINE);
        }
    }

    // 3. Draw subtle region floor labels for any 1, 2, 3, 4+ tiling.
    let label_font = 22.0;
    let label_color = Color::from_rgba(255, 255, 255, 52);
    for region in regions {
        let label = format!("REGION #{}", region.id);
        let dims = measure_text(&label, None, label_font as u16, 1.0);
        let cx = region.bounds.center().x;
        let ly = region.bounds.min_y().max(top_wall) + 34.0;
        draw_text(&label, cx - dims.width * 0.5, ly, label_font, label_color);
    }
}

fn draw_dashed_vertical(x: f32, y_start: f32, y_end: f32, color: Color) {
    let mut y = y_start;
    while y < y_end {
        let seg_end = (y + draw::OVERLAP_DASH_LEN).min(y_end);
        draw_line(x, y, x, seg_end, draw::OVERLAP_LINE_WIDTH, color);
        y += draw::OVERLAP_DASH_LEN + draw::OVERLAP_DASH_GAP;
    }
}

fn draw_dashed_horizontal(y: f32, x_start: f32, x_end: f32, color: Color) {
    let mut x = x_start;
    while x < x_end {
        let seg_end = (x + draw::OVERLAP_DASH_LEN).min(x_end);
        draw_line(x, y, seg_end, y, draw::OVERLAP_LINE_WIDTH, color);
        x += draw::OVERLAP_DASH_LEN + draw::OVERLAP_DASH_GAP;
    }
}

fn draw_tank(tank_state: &RenderTank, is_local: bool) {
    let forward = Vec2::from_angle(tank_state.hull_angle);
    let right = forward.perp();
    let colors = palette::tank_palette(tank_state.color_index);

    draw_tracks(tank_state, forward, right);
    draw_hull(tank_state, forward, colors);
    draw_turret(tank_state, colors);
    draw_hp_bar(tank_state);
    draw_name_tag(tank_state, is_local);
}

fn draw_hp_bar(tank_state: &RenderTank) {
    let ratio = (tank_state.hp as f32 / tank::MAX_HP as f32).clamp(0.0, 1.0);
    let w = 42.0;
    let h = 5.0;
    let x = tank_state.pos.x - w * 0.5;
    let y = tank_state.pos.y - 26.0;
    let fill = if ratio > 0.5 {
        Color::from_rgba(82, 214, 108, 235)
    } else if ratio > 0.25 {
        Color::from_rgba(240, 192, 62, 235)
    } else {
        Color::from_rgba(228, 76, 68, 235)
    };
    draw_rectangle(x, y, w, h, Color::from_rgba(12, 16, 22, 210));
    draw_rectangle(x, y, w * ratio, h, fill);
}

fn draw_tracks(tank_state: &RenderTank, forward: Vec2, right: Vec2) {
    let phases = [
        (-1.0, tank_state.left_tread_phase),
        (1.0, tank_state.right_tread_phase),
    ];
    let half_tread_len = tank::TREAD_SIZE.x * 0.5;
    let half_tread_width = tank::TREAD_SIZE.y * 0.5 - draw::TREAD_CLEAT_INSET;

    for (side_sign, phase) in phases {
        let track_center = tank_state.pos + right * (tank::TREAD_LATERAL_OFFSET * side_sign);
        draw_rectangle_ex(
            track_center.x,
            track_center.y,
            tank::TREAD_SIZE.x,
            tank::TREAD_SIZE.y,
            DrawRectangleParams {
                offset: vec2(0.5, 0.5),
                rotation: tank_state.hull_angle,
                color: palette::TREAD_BASE,
            },
        );

        let mut offset = -half_tread_len + phase;
        while offset <= half_tread_len {
            let cleat_center = track_center + forward * offset;
            let p1 = cleat_center - right * half_tread_width;
            let p2 = cleat_center + right * half_tread_width;
            draw_line(
                p1.x,
                p1.y,
                p2.x,
                p2.y,
                draw::TREAD_CLEAT_WIDTH,
                palette::TREAD_CLEAT,
            );
            offset += tank::TREAD_CLEAT_SPACING;
        }
    }
}

fn draw_hull(tank_state: &RenderTank, forward: Vec2, colors: palette::TankPalette) {
    draw_rectangle_ex(
        tank_state.pos.x,
        tank_state.pos.y,
        tank::HULL_SIZE.x,
        tank::HULL_SIZE.y,
        DrawRectangleParams {
            offset: vec2(0.5, 0.5),
            rotation: tank_state.hull_angle,
            color: colors.hull,
        },
    );

    // Front glacis stripe so the hull's front orientation is unmistakable
    let front_marker =
        tank_state.pos + forward * (tank::HULL_SIZE.x * draw::HULL_STRIPE_OFFSET_RATIO);
    draw_rectangle_ex(
        front_marker.x,
        front_marker.y,
        draw::HULL_STRIPE_WIDTH,
        tank::HULL_SIZE.y - draw::HULL_STRIPE_HEIGHT_INSET,
        DrawRectangleParams {
            offset: vec2(0.5, 0.5),
            rotation: tank_state.hull_angle,
            color: colors.stripe,
        },
    );
}

fn draw_turret(tank_state: &RenderTank, colors: palette::TankPalette) {
    let barrel_end = tank_state.pos + Vec2::from_angle(tank_state.aim_angle) * tank::BARREL_LENGTH;
    draw_line(
        tank_state.pos.x,
        tank_state.pos.y,
        barrel_end.x,
        barrel_end.y,
        tank::BARREL_WIDTH,
        colors.barrel,
    );
    draw_circle(
        tank_state.pos.x,
        tank_state.pos.y,
        tank::TURRET_RADIUS,
        colors.turret,
    );
}

fn draw_name_tag(tank_state: &RenderTank, is_local: bool) {
    let label = if tank_state.name.is_empty() {
        format!("Tank-{}", tank_state.id)
    } else {
        tank_state.name.clone()
    };

    let dims = measure_text(&label, None, draw::NAME_TAG_FONT_SIZE as u16, 1.0);
    let box_w = dims.width + draw::NAME_TAG_PAD_X * 2.0;
    let box_h = draw::NAME_TAG_HEIGHT;
    let box_x = tank_state.pos.x - box_w * 0.5;
    let box_y = tank_state.pos.y - draw::NAME_TAG_OFFSET_Y - box_h * 0.5;

    draw_rectangle(box_x, box_y, box_w, box_h, palette::NAME_TAG_BG);
    if is_local {
        draw_rectangle_lines(
            box_x,
            box_y,
            box_w,
            box_h,
            draw::NAME_TAG_BORDER_WIDTH,
            palette::NAME_TAG_SELF_BORDER,
        );
    }

    draw_text(
        &label,
        box_x + draw::NAME_TAG_PAD_X,
        box_y + box_h - 4.0,
        draw::NAME_TAG_FONT_SIZE,
        palette::NAME_TAG_TEXT,
    );
}

fn draw_crosshair(pos: Vec2) {
    draw_circle_lines(
        pos.x,
        pos.y,
        draw::CROSSHAIR_RADIUS,
        draw::CROSSHAIR_LINE_WIDTH,
        palette::CROSSHAIR,
    );
    for dir in [Vec2::X, Vec2::NEG_X, Vec2::Y, Vec2::NEG_Y] {
        let inner = pos + dir * draw::CROSSHAIR_INNER_GAP;
        let outer = pos + dir * draw::CROSSHAIR_OUTER_LEN;
        draw_line(
            inner.x,
            inner.y,
            outer.x,
            outer.y,
            draw::CROSSHAIR_LINE_WIDTH,
            palette::CROSSHAIR,
        );
    }
}

fn draw_hud(state: &ClientState, drawn_obstacles: usize) {
    let region_label = state
        .current_region
        .map_or_else(|| "?".to_owned(), |id| format!("#{id}"));
    let tick_text = match state.server_tick {
        Some(tick) => format!(
            "Region {region_label} ({} regions) | Server tick: {tick}",
            state.regions.len()
        ),
        None => format!(
            "Region {region_label} ({} regions) | Waiting for snapshot...",
            state.regions.len()
        ),
    };
    let tank_text = match state.local_tank() {
        Some(t) => format!(
            "Tank #{}: ({:.0}, {:.0}) | Active tanks: {}",
            t.id,
            t.pos.x,
            t.pos.y,
            state.tanks.len()
        ),
        None => format!(
            "Tank: waiting for server... | Active tanks: {}",
            state.tanks.len()
        ),
    };

    let top_scores = if state.scores.is_empty() {
        "Scores: none yet".to_owned()
    } else {
        let mut sorted = state.scores.clone();
        sorted.sort_by_key(|a| std::cmp::Reverse(a.1));
        let entries: Vec<String> = sorted
            .iter()
            .take(4)
            .map(|(id, score)| {
                let name = state
                    .tanks
                    .get(id)
                    .map_or_else(|| format!("#{id}"), |t| t.name.clone());
                format!("{name}: {score}")
            })
            .collect();
        format!("Scores: {}", entries.join(" | "))
    };

    let lines = [
        format!("FPS: {} | {tick_text}", get_fps()),
        tank_text,
        top_scores,
        format!(
            "Bullets: {} | Obstacles: {drawn_obstacles}/{}",
            state.bullets.len(),
            state.map.total_obstacles()
        ),
        "WASD/Arrows: drive | Mouse: aim | LMB/Space: fire | Esc: quit".to_owned(),
    ];

    let box_height = hud::LINE_HEIGHT * lines.len() as f32 + hud::PADDING_Y;
    draw_rectangle(
        hud::ORIGIN_X,
        hud::ORIGIN_Y,
        hud::WIDTH,
        box_height,
        palette::HUD_BG,
    );

    for (i, line) in lines.iter().enumerate() {
        draw_text(
            line,
            hud::TEXT_X,
            hud::TEXT_BASE_Y + hud::LINE_HEIGHT * i as f32,
            hud::FONT_SIZE,
            WHITE,
        );
    }
}
