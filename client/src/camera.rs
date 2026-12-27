//! Fixed world-space FOV viewport camera with aspect-preserving letterboxing and frustum culling.

use crate::config::view;
use macroquad::prelude::*;
use simulation::config::arena;

/// Pure projection geometry describing the centered fixed-FOV viewport on screen.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LetterboxProjection {
    pub center: Vec2,
    pub view_rect: Rect,
    /// OpenGL-style bottom-left viewport `(x, y, width, height)` for [`Camera2D::viewport`].
    pub gl_viewport: (i32, i32, i32, i32),
    /// Top-left screen-space rectangle where the game viewport is drawn.
    pub screen_rect: Rect,
}

/// Computes a centered, aspect-preserving fixed-FOV projection for `logical_view` inside `screen`,
/// clamping the camera center cleanly within `arena_size`.
#[must_use]
pub fn compute_letterbox_projection(
    target: Vec2,
    screen: Vec2,
    logical_view: Vec2,
    arena_size: Vec2,
) -> LetterboxProjection {
    let screen = vec2(screen.x.max(1.0), screen.y.max(1.0));
    let logical_view = vec2(logical_view.x.max(1.0), logical_view.y.max(1.0));
    let half = logical_view * 0.5;

    let mut center = target;
    for axis in 0..2 {
        center[axis] = if logical_view[axis] >= arena_size[axis] {
            arena_size[axis] * 0.5
        } else {
            center[axis].clamp(half[axis], arena_size[axis] - half[axis])
        };
    }

    let view_rect = Rect::new(
        center.x - half.x,
        center.y - half.y,
        logical_view.x,
        logical_view.y,
    );

    let scale = (screen.x / logical_view.x).min(screen.y / logical_view.y);
    let vp_w = (logical_view.x * scale).round().max(1.0);
    let vp_h = (logical_view.y * scale).round().max(1.0);
    let vp_x = ((screen.x - vp_w) * 0.5).floor().max(0.0);
    let vp_y_top = ((screen.y - vp_h) * 0.5).floor().max(0.0);
    let vp_y_gl = (screen.y - vp_y_top - vp_h).round().max(0.0);

    LetterboxProjection {
        center,
        view_rect,
        gl_viewport: (vp_x as i32, vp_y_gl as i32, vp_w as i32, vp_h as i32),
        screen_rect: Rect::new(vp_x, vp_y_top, vp_w, vp_h),
    }
}

/// Converts a top-left screen-space pixel position into world coordinates for the active viewport.
#[must_use]
pub fn project_screen_to_world(screen_pos: Vec2, screen_rect: Rect, view_rect: Rect) -> Vec2 {
    let u = (screen_pos.x - screen_rect.x) / screen_rect.w.max(1.0);
    let v = (screen_pos.y - screen_rect.y) / screen_rect.h.max(1.0);
    vec2(view_rect.x + u * view_rect.w, view_rect.y + v * view_rect.h)
}

/// Manages the 2D fixed-FOV world-space camera and viewport bounds.
pub struct ViewportCamera {
    center: Vec2,
    view_rect: Rect,
    screen_rect: Rect,
    camera: Camera2D,
}

impl ViewportCamera {
    #[must_use]
    pub fn new(initial_target: Vec2) -> Self {
        let mut cam = Self {
            center: initial_target,
            view_rect: Rect::default(),
            screen_rect: Rect::default(),
            camera: Camera2D::default(),
        };
        cam.rebuild_projection();
        cam
    }

    /// Smoothly interpolates the camera toward `target` and clamps to arena borders.
    pub fn follow(&mut self, target: Vec2, dt: f32) {
        let alpha = 1.0 - (-view::FOLLOW_SHARPNESS * dt).exp();
        self.center = self.center.lerp(target, alpha);
        self.rebuild_projection();
    }

    /// Activates the fixed-FOV world-space camera for subsequent draw calls.
    pub fn apply(&self) {
        set_camera(&self.camera);
    }

    /// Converts a screen-space pixel coordinate (e.g. mouse cursor) into world space.
    #[must_use]
    pub fn screen_to_world(&self, screen_pos: Vec2) -> Vec2 {
        project_screen_to_world(screen_pos, self.screen_rect, self.view_rect)
    }

    /// World-space rectangle currently visible on screen.
    #[must_use]
    pub const fn visible_rect(&self) -> Rect {
        self.view_rect
    }

    /// Returns `true` if a circle of `radius` at `pos` intersects the viewport.
    #[must_use]
    pub fn is_circle_visible(&self, pos: Vec2, radius: f32) -> bool {
        pos.x + radius >= self.view_rect.x
            && pos.x - radius <= self.view_rect.right()
            && pos.y + radius >= self.view_rect.y
            && pos.y - radius <= self.view_rect.bottom()
    }

    fn rebuild_projection(&mut self) {
        let screen = vec2(screen_width().max(1.0), screen_height().max(1.0));
        let logical = vec2(view::VIEW_WORLD_WIDTH, view::VIEW_WORLD_HEIGHT);
        let proj = compute_letterbox_projection(self.center, screen, logical, arena::SIZE);

        self.center = proj.center;
        self.view_rect = proj.view_rect;
        self.screen_rect = proj.screen_rect;

        // Macroquad negates `zoom.y` automatically when `render_target` is `None`.
        self.camera = Camera2D {
            target: proj.center,
            zoom: vec2(2.0 / logical.x, 2.0 / logical.y),
            viewport: Some(proj.gl_viewport),
            ..Default::default()
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LOGICAL: Vec2 = Vec2::new(view::VIEW_WORLD_WIDTH, view::VIEW_WORLD_HEIGHT);

    #[test]
    fn fixed_world_fov_holds_constant_across_all_window_sizes() {
        let sizes = [
            vec2(800.0, 600.0),
            vec2(1280.0, 720.0),
            vec2(1920.0, 1080.0),
            vec2(2560.0, 1080.0),
            vec2(1600.0, 500.0),
        ];

        for screen in sizes {
            let proj =
                compute_letterbox_projection(vec2(1000.0, 700.0), screen, LOGICAL, arena::SIZE);
            assert_eq!(proj.view_rect.w, view::VIEW_WORLD_WIDTH);
            assert_eq!(proj.view_rect.h, view::VIEW_WORLD_HEIGHT);
            // Viewport aspect ratio matches 16:9 within 1px rounding tolerance.
            let vp_aspect = proj.screen_rect.w / proj.screen_rect.h;
            let expected_aspect = view::VIEW_WORLD_WIDTH / view::VIEW_WORLD_HEIGHT;
            assert!(
                (vp_aspect - expected_aspect).abs() < 0.01,
                "aspect mismatch for {screen:?}: {vp_aspect} vs {expected_aspect}"
            );
            // Viewport fits strictly inside the window.
            assert!(proj.screen_rect.x >= 0.0);
            assert!(proj.screen_rect.y >= 0.0);
            assert!(proj.screen_rect.right() <= screen.x + 1.0);
            assert!(proj.screen_rect.bottom() <= screen.y + 1.0);
        }
    }

    #[test]
    fn camera_clamps_to_arena_bounds() {
        let top_left = compute_letterbox_projection(
            vec2(50.0, 50.0),
            vec2(1920.0, 1080.0),
            LOGICAL,
            arena::SIZE,
        );
        assert_eq!(top_left.view_rect.x, 0.0);
        assert_eq!(top_left.view_rect.y, 0.0);

        let bottom_right = compute_letterbox_projection(
            vec2(1990.0, 1390.0),
            vec2(1920.0, 1080.0),
            LOGICAL,
            arena::SIZE,
        );
        assert_eq!(bottom_right.view_rect.right(), arena::SIZE.x);
        assert_eq!(bottom_right.view_rect.bottom(), arena::SIZE.y);
    }

    #[test]
    fn screen_to_world_maps_viewport_corners_and_center_accurately() {
        // Ultrawide 2560x1080 (pillarboxed) and tall 800x600 (letterboxed)
        for screen in [
            vec2(2560.0, 1080.0),
            vec2(800.0, 600.0),
            vec2(1600.0, 500.0),
        ] {
            let proj =
                compute_letterbox_projection(vec2(1000.0, 700.0), screen, LOGICAL, arena::SIZE);

            let top_left = project_screen_to_world(
                vec2(proj.screen_rect.x, proj.screen_rect.y),
                proj.screen_rect,
                proj.view_rect,
            );
            let center = project_screen_to_world(
                vec2(
                    proj.screen_rect.x + proj.screen_rect.w * 0.5,
                    proj.screen_rect.y + proj.screen_rect.h * 0.5,
                ),
                proj.screen_rect,
                proj.view_rect,
            );
            let bottom_right = project_screen_to_world(
                vec2(proj.screen_rect.right(), proj.screen_rect.bottom()),
                proj.screen_rect,
                proj.view_rect,
            );

            assert!((top_left.x - proj.view_rect.x).abs() < 1e-3);
            assert!((top_left.y - proj.view_rect.y).abs() < 1e-3);
            assert!((center.x - proj.center.x).abs() < 1e-3);
            assert!((center.y - proj.center.y).abs() < 1e-3);
            assert!((bottom_right.x - proj.view_rect.right()).abs() < 1e-3);
            assert!((bottom_right.y - proj.view_rect.bottom()).abs() < 1e-3);
        }
    }
}
