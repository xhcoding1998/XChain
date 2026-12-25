use anyhow::Result;
use ferrum_core::config::RoutingMode;
use tiny_skia::{
    Color, FillRule, LineCap, LineJoin, Paint, PathBuilder, Pixmap, Stroke, Transform,
};
use tray_icon::menu::{CheckMenuItem, Menu, MenuId, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, TrayIcon, TrayIconBuilder};

pub struct TrayHandle {
    tray: TrayIcon,
    pub show_id: MenuId,
    pub toggle_connect_id: MenuId,
    pub mode_rule_id: MenuId,
    pub mode_global_id: MenuId,
    pub tun_id: MenuId,
    pub quit_id: MenuId,
    toggle_connect_item: MenuItem,
    mode_rule_item: CheckMenuItem,
    mode_global_item: CheckMenuItem,
    tun_item: CheckMenuItem,
}

impl TrayHandle {
    /// Keep the Windows right-click tray labels, checkmarks & tooltip strictly synced to live app state.
    pub fn sync_state(&self, connected: bool, mode: RoutingMode, tun_enabled: bool) {
        self.toggle_connect_item
            .set_text(if connected { "断开连接" } else { "立即连接" });
        self.mode_rule_item.set_checked(mode != RoutingMode::Global);
        self.mode_global_item.set_checked(mode == RoutingMode::Global);
        self.tun_item.set_checked(tun_enabled);

        let mode_label = if mode == RoutingMode::Global {
            "全局模式"
        } else {
            "规则模式"
        };
        let tip = if connected {
            format!("X链 · 已连接（{mode_label}）")
        } else {
            "X链 · 未连接".to_string()
        };
        let _ = self.tray.set_tooltip(Some(tip));
    }
}

/// Renders the X链 (XChain) matte-obsidian interlocking double-ring icon (used for both Tray & Windows Taskbar!).
pub fn render_app_icon_rgba(size: u32) -> Vec<u8> {
    let mut pm = Pixmap::new(size, size).expect("icon pixmap");
    let s = size as f32 / 32.0;

    // 1. Matte Obsidian squircle (#14161A) — Studio Porcelain primary ink, timeless & crisp
    let mut bg_paint = Paint::default();
    bg_paint.anti_alias = true;
    bg_paint.set_color(Color::from_rgba8(20, 22, 26, 255));

    let r = 8.5 * s;
    let w = size as f32;
    let h = size as f32;
    let mut pb = PathBuilder::new();
    pb.move_to(r, 0.0);
    pb.line_to(w - r, 0.0);
    pb.quad_to(w, 0.0, w, r);
    pb.line_to(w, h - r);
    pb.quad_to(w, h, w - r, h);
    pb.line_to(r, h);
    pb.quad_to(0.0, h, 0.0, h - r);
    pb.line_to(0.0, r);
    pb.quad_to(0.0, 0.0, r, 0.0);
    pb.close();
    if let Some(path) = pb.finish() {
        pm.fill_path(&path, &bg_paint, FillRule::Winding, Transform::identity(), None);
    }

    // Subtle 1px inner glass hairline rim
    let mut rim_paint = Paint::default();
    rim_paint.anti_alias = true;
    rim_paint.set_color(Color::from_rgba8(255, 255, 255, 36));
    let mut rim_pb = PathBuilder::new();
    let pad = 0.8 * s;
    let rr = 8.0 * s;
    rim_pb.move_to(pad + rr, pad);
    rim_pb.line_to(w - pad - rr, pad);
    rim_pb.quad_to(w - pad, pad, w - pad, pad + rr);
    rim_pb.line_to(w - pad, h - pad - rr);
    rim_pb.quad_to(w - pad, h - pad, w - pad - rr, h - pad);
    rim_pb.line_to(pad + rr, h - pad);
    rim_pb.quad_to(pad, h - pad, pad, h - pad - rr);
    rim_pb.line_to(pad, pad + rr);
    rim_pb.quad_to(pad, pad, pad + rr, pad);
    rim_pb.close();
    if let Some(path) = rim_pb.finish() {
        pm.stroke_path(
            &path,
            &rim_paint,
            &Stroke {
                width: 1.0 * s,
                ..Stroke::default()
            },
            Transform::identity(),
            None,
        );
    }

    // 2. X链 「01 · 墨曜双环扣」 — exact 1:1 match with Android X链 icon & logo.svg!
    let sc = size as f32 / 128.0;
    let cx = 64.0 * sc;
    let cy = 64.0 * sc;

    // Capsule link path centered at (64, 64): x=22..106, y=47..81, r=17
    let build_capsule = || {
        let mut p = PathBuilder::new();
        let x0 = 39.0 * sc;
        let x1 = 89.0 * sc;
        let y0 = 47.0 * sc;
        let y1 = 81.0 * sc;
        let r = 17.0 * sc;
        let k = 0.55228475 * r;
        p.move_to(x0, y0);
        p.line_to(x1, y0);
        p.cubic_to(x1 + k, y0, x1 + r, y0 + r - k, x1 + r, y0 + r);
        p.cubic_to(x1 + r, y0 + r + k, x1 + k, y1, x1, y1);
        p.line_to(x0, y1);
        p.cubic_to(x0 - k, y1, x0 - r, y0 + r + k, x0 - r, y0 + r);
        p.cubic_to(x0 - r, y0 + r - k, x0 - k, y0, x0, y0);
        p.close();
        p.finish()
    };

    if let Some(link_path) = build_capsule() {
        let rot_pos = Transform::from_rotate_at(45.0, cx, cy);
        let rot_neg = Transform::from_rotate_at(-45.0, cx, cy);

        let mut blue_paint = Paint::default();
        blue_paint.anti_alias = true;
        blue_paint.set_color(Color::from_rgba8(47, 123, 255, 255));

        let mut ko_paint = Paint::default();
        ko_paint.anti_alias = true;
        ko_paint.set_color(Color::from_rgba8(20, 22, 26, 255));

        let mut white_paint = Paint::default();
        white_paint.anti_alias = true;
        white_paint.set_color(Color::from_rgba8(255, 255, 255, 255));

        let link_stroke = Stroke {
            width: 13.5 * sc,
            line_cap: LineCap::Round,
            line_join: LineJoin::Round,
            ..Stroke::default()
        };
        let ko_stroke = Stroke {
            width: 21.5 * sc,
            line_cap: LineCap::Butt,
            line_join: LineJoin::Round,
            ..Stroke::default()
        };

        // Back blue link (+45 deg)
        pm.stroke_path(&link_path, &blue_paint, &link_stroke, rot_pos, None);
        // Front white link (-45 deg) with obsidian knockout
        pm.stroke_path(&link_path, &ko_paint, &ko_stroke, rot_neg, None);
        pm.stroke_path(&link_path, &white_paint, &link_stroke, rot_neg, None);

        // Top-left weave overpass (+45 deg)
        let mut ko_seg = PathBuilder::new();
        ko_seg.move_to(40.0 * sc, 47.0 * sc);
        ko_seg.line_to(58.0 * sc, 47.0 * sc);
        if let Some(seg) = ko_seg.finish() {
            pm.stroke_path(&seg, &ko_paint, &ko_stroke, rot_pos, None);
        }
        let mut ov_seg = PathBuilder::new();
        ov_seg.move_to(36.0 * sc, 47.0 * sc);
        ov_seg.line_to(60.0 * sc, 47.0 * sc);
        if let Some(seg) = ov_seg.finish() {
            pm.stroke_path(&seg, &blue_paint, &link_stroke, rot_pos, None);
        }
    }

    // Un-premultiply RGBA for Windows Icon / winit
    let mut rgba = Vec::with_capacity((size * size * 4) as usize);
    for px in pm.pixels() {
        let c = px.demultiply();
        rgba.push(c.red());
        rgba.push(c.green());
        rgba.push(c.blue());
        rgba.push(c.alpha());
    }
    rgba
}

pub fn create_system_tray(
    initial_connected: bool,
    initial_mode: RoutingMode,
    initial_tun: bool,
) -> Result<TrayHandle> {
    let menu = Menu::new();
    let show = MenuItem::new("显示 X链 主窗口", true, None);
    let toggle_connect = MenuItem::new(
        if initial_connected {
            "断开连接"
        } else {
            "立即连接"
        },
        true,
        None,
    );
    let mode_rule = CheckMenuItem::new("规则模式", true, initial_mode != RoutingMode::Global, None);
    let mode_global = CheckMenuItem::new("全局模式", true, initial_mode == RoutingMode::Global, None);
    let tun_item = CheckMenuItem::new("TUN 增强", true, initial_tun, None);
    let quit = MenuItem::new("彻底退出", true, None);

    menu.append(&show)?;
    menu.append(&PredefinedMenuItem::separator())?;
    menu.append(&toggle_connect)?;
    menu.append(&PredefinedMenuItem::separator())?;
    menu.append(&mode_rule)?;
    menu.append(&mode_global)?;
    menu.append(&PredefinedMenuItem::separator())?;
    menu.append(&tun_item)?;
    menu.append(&PredefinedMenuItem::separator())?;
    menu.append(&quit)?;

    let mode_label = if initial_mode == RoutingMode::Global {
        "全局模式"
    } else {
        "规则模式"
    };
    let tooltip = if initial_connected {
        format!("X链 · 已连接（{mode_label}）")
    } else {
        "X链 · 未连接".to_string()
    };

    let icon = Icon::from_rgba(render_app_icon_rgba(32), 32, 32)?;
    let tray = TrayIconBuilder::new()
        .with_menu(Box::new(menu))
        .with_menu_on_left_click(false)
        .with_tooltip(tooltip)
        .with_icon(icon)
        .build()?;

    Ok(TrayHandle {
        tray,
        show_id: show.id().clone(),
        toggle_connect_id: toggle_connect.id().clone(),
        mode_rule_id: mode_rule.id().clone(),
        mode_global_id: mode_global.id().clone(),
        tun_id: tun_item.id().clone(),
        quit_id: quit.id().clone(),
        toggle_connect_item: toggle_connect,
        mode_rule_item: mode_rule,
        mode_global_item: mode_global,
        tun_item,
    })
}
