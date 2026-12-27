//! Whole-arena god-view rendering, shard zone overlays, and live cluster telemetry panel.

use crate::config::{palette, view};
use crate::state::DebugClusterState;
use macroquad::prelude::*;
use protocol::{NodeId, NodeRole, PowerUpKind, TankSnapshot};
use simulation::config::{arena, bullet, powerup, tank};
use std::time::Instant;

/// Renders the entire arena map plus the side telemetry HUD panel.
pub fn render_frame(state: &DebugClusterState) {
    clear_background(palette::CANVAS_BG);
    let now = Instant::now();

    let win_w = screen_width().max(1.0);
    let win_h = screen_height().max(1.0);
    let panel_w = if state.options.show_panel {
        view::PANEL_WIDTH_PX.min(win_w * 0.42)
    } else {
        0.0
    };
    let canvas_w = (win_w - panel_w).max(1.0);
    let cam = build_whole_map_camera(canvas_w, win_h);

    set_camera(&cam);
    draw_rectangle(0.0, 0.0, arena::SIZE.x, arena::SIZE.y, palette::ARENA_BG);
    draw_grid();
    if state.options.show_zones {
        draw_zones(state, now);
    }
    draw_obstacles(state);
    draw_powerups(state, now);
    draw_bullets_and_impacts(state, now);
    if state.options.show_ghosts {
        for (observer_id, ghost) in state.ghost_tanks(now) {
            draw_ghost_tank(observer_id, ghost);
        }
    }
    for (owner_id, auth) in state.authoritative_tanks(now) {
        draw_authoritative_tank(owner_id, auth);
    }

    set_default_camera();
    if state.options.show_panel {
        draw_telemetry_panel(state, canvas_w, panel_w, win_h, now);
    } else {
        draw_text(
            "Press [H] for telemetry panel | [G] ghosts | [Z] zones | [0-9] focus",
            12.0,
            24.0,
            18.0,
            palette::TEXT_MUTED,
        );
    }
}

fn build_whole_map_camera(canvas_w: f32, win_h: f32) -> Camera2D {
    let avail_w = (canvas_w - 2.0 * view::MAP_MARGIN_PX).max(1.0);
    let avail_h = (win_h - 2.0 * view::MAP_MARGIN_PX).max(1.0);
    let scale = (avail_w / arena::SIZE.x).min(avail_h / arena::SIZE.y);

    let vp_w = (arena::SIZE.x * scale).round().max(1.0);
    let vp_h = (arena::SIZE.y * scale).round().max(1.0);
    let vp_x = ((canvas_w - vp_w) * 0.5).floor().max(0.0);
    let vp_y_top = ((win_h - vp_h) * 0.5).floor().max(0.0);
    let vp_y_gl = (win_h - vp_y_top - vp_h).round().max(0.0);

    Camera2D {
        target: arena::SIZE * 0.5,
        zoom: vec2(2.0 / arena::SIZE.x, 2.0 / arena::SIZE.y),
        viewport: Some((vp_x as i32, vp_y_gl as i32, vp_w as i32, vp_h as i32)),
        ..Default::default()
    }
}

fn draw_grid() {
    let mut x = 0.0;
    while x <= arena::SIZE.x {
        draw_line(x, 0.0, x, arena::SIZE.y, 1.5, palette::GRID_LINE);
        x += arena::GRID_SPACING;
    }
    let mut y = 0.0;
    while y <= arena::SIZE.y {
        draw_line(0.0, y, arena::SIZE.x, y, 1.5, palette::GRID_LINE);
        y += arena::GRID_SPACING;
    }
}

fn draw_zones(state: &DebugClusterState, now: Instant) {
    let left_wall = arena::BORDER_THICKNESS;
    let right_wall = arena::SIZE.x - arena::BORDER_THICKNESS;
    let top_wall = arena::BORDER_THICKNESS;
    let bottom_wall = arena::SIZE.y - arena::BORDER_THICKNESS;
    let half = arena::HANDOFF_HALF_WIDTH;
    const EDGE_EPS: f32 = 1.0;

    let regions = state.online_regions(now);

    // 1. Dynamic per-region translucent tint & label for any N-region 2D tiling.
    for &(owner_id, region) in &regions {
        let b = region.bounds;
        let rx0 = b.min_x().max(left_wall);
        let ry0 = b.min_y().max(top_wall);
        let rx1 = b.max_x().min(right_wall);
        let ry1 = b.max_y().min(bottom_wall);
        let accent = palette::shard_accent(owner_id);
        let tint = Color::new(accent.r, accent.g, accent.b, 0.10);
        draw_rectangle(rx0, ry0, (rx1 - rx0).max(0.0), (ry1 - ry0).max(0.0), tint);
    }

    // 2. Interior crossover bands along every shared vertical and horizontal region boundary.
    for &(_, region) in &regions {
        let b = region.bounds;
        if b.max_x() < arena::SIZE.x - EDGE_EPS {
            let split_x = b.max_x();
            let y0 = b.min_y().max(top_wall);
            let y1 = b.max_y().min(bottom_wall);
            let bx0 = (split_x - half).max(left_wall);
            let bx1 = (split_x + half).min(right_wall);
            draw_rectangle(
                bx0,
                y0,
                (bx1 - bx0).max(0.0),
                (y1 - y0).max(0.0),
                palette::HANDOFF_FILL,
            );
            draw_dashed_v(bx0, y0, y1, 20.0, 14.0, 3.0, palette::HANDOFF_LINE);
            draw_dashed_v(bx1, y0, y1, 20.0, 14.0, 3.0, palette::HANDOFF_LINE);
            draw_dashed_v(split_x, y0, y1, 26.0, 14.0, 3.5, palette::SPLIT_LINE);
        }
        if b.max_y() < arena::SIZE.y - EDGE_EPS {
            let split_y = b.max_y();
            let x0 = b.min_x().max(left_wall);
            let x1 = b.max_x().min(right_wall);
            let by0 = (split_y - half).max(top_wall);
            let by1 = (split_y + half).min(bottom_wall);
            draw_rectangle(
                x0,
                by0,
                (x1 - x0).max(0.0),
                (by1 - by0).max(0.0),
                palette::HANDOFF_FILL,
            );
            draw_dashed_h(by0, x0, x1, 20.0, 14.0, 3.0, palette::HANDOFF_LINE);
            draw_dashed_h(by1, x0, x1, 20.0, 14.0, 3.0, palette::HANDOFF_LINE);
            draw_dashed_h(split_y, x0, x1, 26.0, 14.0, 3.5, palette::SPLIT_LINE);
        }
    }

    // 3. Outer ghost-visibility outline for focused node (or all regions when <= 2 regions).
    let ghost_margin = arena::HANDOFF_HALF_WIDTH + arena::GHOST_VISIBILITY_MARGIN;
    for &(owner_id, region) in &regions {
        let draw_ghost_box = state
            .options
            .focus_node
            .map_or(regions.len() <= 2, |focus| focus == owner_id);
        if !draw_ghost_box {
            continue;
        }
        let g = region.bounds.inflated(ghost_margin);
        let gx0 = g.min_x().max(left_wall);
        let gy0 = g.min_y().max(top_wall);
        let gx1 = g.max_x().min(right_wall);
        let gy1 = g.max_y().min(bottom_wall);
        draw_rectangle_lines(
            gx0,
            gy0,
            (gx1 - gx0).max(0.0),
            (gy1 - gy0).max(0.0),
            2.0,
            palette::BULLET_GHOST_LINE,
        );
    }

    // 4. Region title badges inside every active region.
    for &(owner_id, region) in &regions {
        let b = region.bounds;
        let rx0 = b.min_x().max(left_wall);
        let ry0 = b.min_y().max(top_wall);
        let accent = palette::shard_accent(owner_id);
        draw_text(
            format!("REGION #{} (N#{owner_id})", region.id),
            rx0 + 18.0,
            ry0 + 38.0,
            30.0,
            Color::new(accent.r, accent.g, accent.b, 0.85),
        );
    }
}

fn draw_dashed_v(x: f32, y0: f32, y1: f32, dash: f32, gap: f32, width: f32, color: Color) {
    let mut y = y0;
    while y < y1 {
        let end = (y + dash).min(y1);
        draw_line(x, y, x, end, width, color);
        y += dash + gap;
    }
}

fn draw_dashed_h(y: f32, x0: f32, x1: f32, dash: f32, gap: f32, width: f32, color: Color) {
    let mut x = x0;
    while x < x1 {
        let end = (x + dash).min(x1);
        draw_line(x, y, end, y, width, color);
        x += dash + gap;
    }
}

fn draw_obstacles(state: &DebugClusterState) {
    for wall in &state.map.walls {
        draw_rectangle(wall.x, wall.y, wall.w, wall.h, palette::WALL_FILL);
        draw_rectangle_lines(wall.x, wall.y, wall.w, wall.h, 2.5, palette::WALL_OUTLINE);
    }
    for rock in &state.map.rocks {
        draw_circle(rock.pos.x, rock.pos.y, rock.radius, palette::ROCK_FILL);
        draw_circle_lines(
            rock.pos.x,
            rock.pos.y,
            rock.radius,
            2.5,
            palette::ROCK_OUTLINE,
        );
    }
}

fn draw_powerups(state: &DebugClusterState, now: Instant) {
    for pu in state.powerups(now) {
        let (fill, label) = match pu.kind {
            PowerUpKind::SpeedBoost => (Color::from_rgba(64, 196, 255, 230), "S"),
            PowerUpKind::RapidFire => (Color::from_rgba(255, 168, 52, 230), "R"),
            PowerUpKind::Repair => (Color::from_rgba(88, 224, 118, 230), "+"),
        };
        draw_circle(pu.position.x, pu.position.y, powerup::RADIUS, fill);
        draw_circle_lines(pu.position.x, pu.position.y, powerup::RADIUS, 2.5, WHITE);
        draw_text(
            format!("{label}#{}", pu.id),
            pu.position.x - 16.0,
            pu.position.y + 8.0,
            24.0,
            BLACK,
        );
    }
}

fn draw_bullets_and_impacts(state: &DebugClusterState, now: Instant) {
    if state.options.show_ghosts {
        for (_, b) in state.ghost_bullets(now) {
            draw_circle_lines(
                b.position.x,
                b.position.y,
                bullet::RADIUS + 3.0,
                2.5,
                palette::BULLET_GHOST,
            );
        }
    }
    for (owner_id, b) in state.authoritative_bullets(now) {
        draw_circle(
            b.position.x,
            b.position.y,
            bullet::RADIUS + 1.5,
            palette::BULLET_AUTH,
        );
        draw_circle_lines(
            b.position.x,
            b.position.y,
            bullet::RADIUS + 3.0,
            1.5,
            palette::shard_accent(owner_id),
        );
    }
    for impact in state.impacts(now) {
        let ratio = (impact.ttl / bullet::IMPACT_LIFETIME).clamp(0.0, 1.0);
        let radius = 8.0 + (1.0 - ratio) * 16.0;
        draw_circle(
            impact.position.x,
            impact.position.y,
            radius,
            Color::new(1.0, 0.6, 0.2, ratio * 0.75),
        );
    }
}

fn draw_authoritative_tank(owner_id: NodeId, t: &TankSnapshot) {
    let hull_color = palette::tank_color(t.color_index);
    let accent = palette::shard_accent(owner_id);

    draw_rectangle_ex(
        t.position.x,
        t.position.y,
        tank::HULL_SIZE.x,
        tank::HULL_SIZE.y,
        DrawRectangleParams {
            offset: vec2(0.5, 0.5),
            rotation: t.rotation,
            color: hull_color,
        },
    );
    let barrel_end = t.position + Vec2::from_angle(t.aim_angle) * tank::BARREL_LENGTH;
    draw_line(
        t.position.x,
        t.position.y,
        barrel_end.x,
        barrel_end.y,
        tank::BARREL_WIDTH,
        WHITE,
    );
    draw_circle(t.position.x, t.position.y, tank::TURRET_RADIUS, hull_color);
    draw_circle_lines(
        t.position.x,
        t.position.y,
        tank::COLLISION_RADIUS + 4.0,
        3.0,
        accent,
    );

    // HP bar
    let ratio = (t.hp as f32 / tank::MAX_HP as f32).clamp(0.0, 1.0);
    let bar_w = 46.0;
    let bar_x = t.position.x - bar_w * 0.5;
    let bar_y = t.position.y - 34.0;
    draw_rectangle(bar_x, bar_y, bar_w, 6.0, Color::from_rgba(10, 12, 16, 220));
    draw_rectangle(
        bar_x,
        bar_y,
        bar_w * ratio,
        6.0,
        if ratio > 0.5 {
            palette::CARD_ONLINE
        } else {
            palette::CARD_STALE
        },
    );

    let tag = format!("{} [N{owner_id}]", t.name);
    draw_text(&tag, t.position.x - 44.0, t.position.y - 42.0, 22.0, WHITE);
}

fn draw_ghost_tank(observer_id: NodeId, t: &TankSnapshot) {
    let base = palette::shard_accent(observer_id);
    let fill = Color::new(base.r, base.g, base.b, 0.22);
    let outline = Color::new(base.r, base.g, base.b, 0.72);

    draw_circle(
        t.position.x,
        t.position.y,
        tank::COLLISION_RADIUS + 8.0,
        fill,
    );
    draw_circle_lines(
        t.position.x,
        t.position.y,
        tank::COLLISION_RADIUS + 8.0,
        2.5,
        outline,
    );
    draw_text(
        format!("ghost@N{observer_id}"),
        t.position.x - 42.0,
        t.position.y + 42.0,
        18.0,
        outline,
    );
}

fn draw_telemetry_panel(state: &DebugClusterState, x: f32, width: f32, height: f32, now: Instant) {
    draw_rectangle(x, 0.0, width, height, palette::PANEL_BG);
    draw_line(x, 0.0, x, height, 2.0, palette::PANEL_BORDER);

    let px = x + view::PANEL_PAD_PX;
    let mut y = 28.0;

    draw_text("CLUSTER DEBUG VIEW", px, y, 22.0, palette::TEXT_PRIMARY);
    y += 24.0;

    let leader_str = state
        .active_leader(now)
        .map_or_else(|| "none".to_owned(), |id| format!("Node #{id}"));
    let online_count = state.shards.values().filter(|o| !o.is_stale(now)).count();
    let region_count = state.online_regions(now).len();
    let standby = state.standby_node_ids(now);
    let epoch = state.max_topology_epoch(now);
    let total_tanks = state.authoritative_tanks(now).len();
    let total_bullets = state.authoritative_bullets(now).len();
    let seq = state.max_committed_seq(now);

    for line in [
        format!(
            "Master: {leader_str} | Epoch: {epoch} | Shards: {online_count}/{}",
            state.shards.len()
        ),
        format!("Regions: {region_count} | Standby: {standby:?}"),
        format!("Auth Tanks: {total_tanks} | Bullets: {total_bullets} | Seq: #{seq}"),
        format!(
            "Focus: {} | Ghosts:{} Zones:{}",
            state
                .options
                .focus_node
                .map_or_else(|| "ALL".to_owned(), |id| format!("N#{id}")),
            on_off(state.options.show_ghosts),
            on_off(state.options.show_zones),
        ),
    ] {
        draw_text(&line, px, y, 16.0, palette::TEXT_MUTED);
        y += 20.0;
    }

    let byz = state.excluded_byzantine_leaders(now);
    if !byz.is_empty() {
        draw_text(
            format!("Byzantine excluded: {byz:?}"),
            px,
            y,
            16.0,
            palette::CARD_STALE,
        );
        y += 20.0;
    }

    let scores = state.merged_scores(now);
    let score_line = if scores.is_empty() {
        "Scores: none".to_owned()
    } else {
        let items: Vec<String> = scores
            .iter()
            .take(4)
            .map(|(id, s)| format!("#{id}:{s}"))
            .collect();
        format!("Scores: {}", items.join("  "))
    };
    draw_text(&score_line, px, y, 16.0, palette::CARD_MASTER);
    y += 22.0;

    draw_text(
        "[G] Ghosts  [Z] Zones  [H] Panel  [0-9] Focus",
        px,
        y,
        14.0,
        palette::TEXT_MUTED,
    );
    y += 18.0;
    draw_line(
        px,
        y,
        x + width - view::PANEL_PAD_PX,
        y,
        1.0,
        palette::PANEL_BORDER,
    );
    y += 14.0;

    if state.shards.is_empty() {
        draw_text(
            "Discovering shards on multicast...",
            px,
            y + 10.0,
            17.0,
            palette::TEXT_MUTED,
        );
        return;
    }

    let card_w = width - 2.0 * view::PANEL_PAD_PX;
    for obs in state.shards.values() {
        let snap = &obs.snapshot;
        let stale = obs.is_stale(now);
        let card_h = 118.0;
        if y + card_h > height - 8.0 {
            break;
        }

        let border = if stale {
            palette::CARD_STALE
        } else if snap.role == NodeRole::Matchmaster {
            palette::CARD_MASTER
        } else {
            palette::shard_accent(snap.node_id)
        };
        draw_rectangle(px, y, card_w, card_h, palette::CARD_BG);
        draw_rectangle_lines(px, y, card_w, card_h, 2.0, border);

        let role_tag = match snap.role {
            NodeRole::Matchmaster => "MASTER",
            NodeRole::Worker => "WORKER",
        };
        let status_tag = if stale { "STALE" } else { "ONLINE" };
        let status_color = if stale {
            palette::CARD_STALE
        } else {
            palette::CARD_ONLINE
        };

        let cx = px + 10.0;
        let mut cy = y + 20.0;
        draw_text(
            format!("Node #{} [{role_tag}]", snap.node_id),
            cx,
            cy,
            18.0,
            border,
        );
        draw_text(status_tag, px + card_w - 66.0, cy, 16.0, status_color);
        cy += 19.0;

        let regions: Vec<String> = snap
            .owned_regions
            .iter()
            .map(|r| format!("#{}", r.id))
            .collect();
        let regions_str = if regions.is_empty() {
            "STANDBY".to_owned()
        } else {
            regions.join(",")
        };
        draw_text(
            format!(
                "Regions: {regions_str} | Tick: {} | Seq: {}",
                snap.tick, snap.last_committed_event_seq
            ),
            cx,
            cy,
            15.0,
            palette::TEXT_PRIMARY,
        );
        cy += 18.0;
        draw_text(
            format!(
                "Tanks: {} auth / {} ghost | Bullets: {}/{}",
                snap.authoritative_tanks.len(),
                snap.ghost_tanks.len(),
                snap.authoritative_bullets.len(),
                snap.ghost_bullets.len()
            ),
            cx,
            cy,
            15.0,
            palette::TEXT_PRIMARY,
        );
        cy += 18.0;
        draw_text(
            format!(
                "Clients: {} | Peers: {:?}",
                snap.connected_client_count, snap.connected_peer_ids
            ),
            cx,
            cy,
            15.0,
            palette::TEXT_MUTED,
        );
        cy += 18.0;
        draw_text(
            format!("UDP {}", snap.udp_addr),
            cx,
            cy,
            14.0,
            palette::TEXT_MUTED,
        );

        y += card_h + 10.0;
    }
}

fn on_off(flag: bool) -> &'static str {
    if flag { "ON" } else { "OFF" }
}
