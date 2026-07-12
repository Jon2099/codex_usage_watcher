#![cfg_attr(
    all(target_os = "windows", not(debug_assertions)),
    windows_subsystem = "windows"
)]

use std::{f32::consts::TAU, time::Duration};

use chrono::Utc;
use crossbeam_channel::{Receiver, Sender};
use eframe::egui::{
    self, Align2, Color32, CursorIcon, FontFamily, FontId, Id, PointerButton, Pos2, Rect, Sense,
    Shape, Stroke, StrokeKind, Vec2, ViewportCommand,
};
use tracing_subscriber::EnvFilter;

use usage_listener::{
    codex::{ClientCommand, spawn_client},
    config,
    domain::{ConnectionState, QuotaState, RateLimitWindow},
    udp::{self, UdpHandle},
};

const HOST_SIZE: Vec2 = Vec2::new(248.0, 104.0);
const CARD: Color32 = Color32::from_rgb(17, 20, 26);
const BORDER: Color32 = Color32::from_rgb(48, 54, 66);
const DIVIDER: Color32 = Color32::from_rgb(43, 48, 59);
const TRACK: Color32 = Color32::from_rgb(45, 50, 61);
const WEEKLY: Color32 = Color32::from_rgb(90, 156, 255);
const FIVE_HOUR: Color32 = Color32::from_rgb(124, 255, 178);
const TEXT: Color32 = Color32::from_rgb(244, 245, 247);
const MUTED_TEXT: Color32 = Color32::from_rgb(146, 153, 167);
const LABEL_TEXT: Color32 = Color32::from_rgb(198, 202, 210);

struct UsageWidget {
    state: QuotaState,
    updates: Receiver<QuotaState>,
    commands: Sender<ClientCommand>,
    udp: Option<UdpHandle>,
}

impl UsageWidget {
    fn new(cc: &eframe::CreationContext<'_>) -> Self {
        let mut visuals = egui::Visuals::dark();
        visuals.panel_fill = CARD;
        visuals.window_fill = CARD;
        visuals.extreme_bg_color = CARD;
        cc.egui_ctx.set_visuals(visuals);

        let client = spawn_client();
        let commands = client.command_sender();
        let udp = match config::load() {
            Ok(loaded) => {
                tracing::info!(path = %loaded.path.display(), "loaded configuration");
                match udp::spawn(&loaded.value.udp) {
                    Ok(handle) => handle,
                    Err(error) => {
                        tracing::warn!(%error, "UDP quota service disabled");
                        None
                    }
                }
            }
            Err(error) => {
                tracing::warn!(%error, "configuration unavailable; UDP quota service disabled");
                None
            }
        };
        Self {
            state: QuotaState::default(),
            updates: client.updates,
            commands,
            udp,
        }
    }

    fn quota_or_placeholder(window: &Option<RateLimitWindow>) -> (f32, String) {
        window
            .as_ref()
            .map_or((0.0, "waiting · --:--".into()), |window| {
                (
                    window.remaining_percent(),
                    format!(
                        "{} · {}",
                        window.countdown_label(Utc::now()).replace(' ', ""),
                        window.reset_time_label()
                    ),
                )
            })
    }

    fn status_color(&self) -> Color32 {
        match self.state.connection {
            ConnectionState::Live => Color32::from_rgb(101, 230, 163),
            ConnectionState::Connecting => Color32::from_rgb(255, 190, 85),
            ConnectionState::Offline(_) => Color32::from_rgb(255, 107, 114),
        }
    }

    fn receive_updates(&mut self) {
        while let Ok(update) = self.updates.try_recv() {
            if let Some(udp) = &self.udp {
                udp.publish(update.clone());
            }
            self.state = update;
        }
    }

    fn draw(&mut self, ui: &mut egui::Ui) {
        let origin = ui.max_rect().min;
        let card = Rect::from_min_size(origin, HOST_SIZE);

        ui.painter().rect_filled(card, 0.0, CARD);
        ui.painter().rect_stroke(
            card.shrink(0.5),
            8.0,
            Stroke::new(1.0, BORDER),
            StrokeKind::Inside,
        );
        ui.painter().line_segment(
            [
                origin + Vec2::new(1.0, 28.0),
                origin + Vec2::new(HOST_SIZE.x - 1.0, 28.0),
            ],
            Stroke::new(1.0, DIVIDER),
        );
        ui.painter().line_segment(
            [
                origin + Vec2::new(6.0, 66.0),
                origin + Vec2::new(HOST_SIZE.x - 6.0, 66.0),
            ],
            Stroke::new(1.0, DIVIDER),
        );

        let drag_rect = Rect::from_min_max(origin, origin + Vec2::new(198.0, 28.0));
        let drag = ui.interact(drag_rect, Id::new("drag-surface"), Sense::click_and_drag());
        if ui.input(|input| input.pointer.button_pressed(PointerButton::Primary))
            && drag.interact_pointer_pos().is_some()
        {
            ui.ctx().send_viewport_cmd(ViewportCommand::StartDrag);
        }
        if drag.hovered() {
            ui.ctx().set_cursor_icon(CursorIcon::Grab);
        }

        ui.painter()
            .circle_filled(origin + Vec2::new(9.0, 14.0), 2.7, self.status_color());
        paint_text(
            ui.painter(),
            origin + Vec2::new(18.0, 14.0),
            Align2::LEFT_CENTER,
            "CODEX",
            10.0,
            TEXT,
        );

        let (five_hour, primary_meta) = Self::quota_or_placeholder(&self.state.snapshot.primary);
        let (weekly, secondary_meta) = Self::quota_or_placeholder(&self.state.snapshot.secondary);
        draw_quota_row(
            ui.painter(),
            origin,
            47.0,
            "5H",
            five_hour,
            &primary_meta,
            FIVE_HOUR,
        );
        draw_quota_row(
            ui.painter(),
            origin,
            85.0,
            "WEEK",
            weekly,
            &secondary_meta,
            WEEKLY,
        );

        if action_button(ui, origin + Vec2::new(210.0, 14.0), ActionIcon::Refresh).clicked() {
            let _ = self.commands.send(ClientCommand::Refresh);
        }
        if action_button(ui, origin + Vec2::new(233.0, 14.0), ActionIcon::Close).clicked() {
            let _ = self.commands.send(ClientCommand::Shutdown);
            ui.ctx().send_viewport_cmd(ViewportCommand::Close);
        }
    }
}

impl Drop for UsageWidget {
    fn drop(&mut self) {
        let _ = self.commands.send(ClientCommand::Shutdown);
        if let Some(udp) = &self.udp {
            udp.shutdown();
        }
    }
}

impl eframe::App for UsageWidget {
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.receive_updates();
        ctx.request_repaint_after(Duration::from_secs(1));
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.draw(ui);
    }

    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        CARD.to_normalized_gamma_f32()
    }
}

fn draw_quota_row(
    painter: &egui::Painter,
    origin: Pos2,
    y: f32,
    label: &str,
    remaining_percent: f32,
    metadata: &str,
    color: Color32,
) {
    paint_text(
        painter,
        origin + Vec2::new(9.0, y),
        Align2::LEFT_CENTER,
        label,
        12.0,
        LABEL_TEXT,
    );
    paint_text(
        painter,
        origin + Vec2::new(58.0, y),
        Align2::LEFT_CENTER,
        format!("{remaining_percent:.0}%"),
        17.0,
        TEXT,
    );

    let track = Rect::from_min_size(origin + Vec2::new(112.0, y - 2.0), Vec2::new(42.0, 4.0));
    painter.rect_filled(track, 2.0, TRACK);
    let fill_width = track.width() * remaining_percent.clamp(0.0, 100.0) / 100.0;
    if fill_width > 0.0 {
        painter.rect_filled(
            Rect::from_min_size(track.min, Vec2::new(fill_width, track.height())),
            2.0,
            color,
        );
    }

    paint_text(
        painter,
        origin + Vec2::new(239.0, y),
        Align2::RIGHT_CENTER,
        metadata,
        11.0,
        MUTED_TEXT,
    );
}

fn paint_text(
    painter: &egui::Painter,
    position: Pos2,
    anchor: Align2,
    text: impl ToString,
    size: f32,
    color: Color32,
) {
    painter.text(
        position,
        anchor,
        text,
        FontId::new(size, FontFamily::Proportional),
        color,
    );
}

enum ActionIcon {
    Refresh,
    Close,
}

fn action_button(ui: &mut egui::Ui, center: Pos2, icon: ActionIcon) -> egui::Response {
    let rect = Rect::from_center_size(center, Vec2::splat(18.0));
    let id = match icon {
        ActionIcon::Refresh => Id::new("refresh"),
        ActionIcon::Close => Id::new("close"),
    };
    let response = ui.interact(rect, id, Sense::click());
    let background = if response.is_pointer_button_down_on() {
        Color32::from_rgb(47, 52, 64)
    } else if response.hovered() {
        Color32::from_rgb(39, 44, 54)
    } else {
        Color32::from_rgb(29, 33, 41)
    };
    ui.painter().rect_filled(rect, 4.0, background);
    ui.painter().rect_stroke(
        rect.shrink(0.5),
        4.0,
        Stroke::new(1.0, BORDER),
        StrokeKind::Inside,
    );

    match icon {
        ActionIcon::Refresh => draw_refresh_icon(ui.painter(), center),
        ActionIcon::Close => {
            let stroke = Stroke::new(1.2, TEXT);
            ui.painter().line_segment(
                [center + Vec2::new(-2.7, -2.7), center + Vec2::new(2.7, 2.7)],
                stroke,
            );
            ui.painter().line_segment(
                [center + Vec2::new(2.7, -2.7), center + Vec2::new(-2.7, 2.7)],
                stroke,
            );
        }
    }
    response.on_hover_cursor(CursorIcon::PointingHand)
}

fn draw_refresh_icon(painter: &egui::Painter, center: Pos2) {
    let radius = 3.7;
    let start = -TAU * 0.17;
    let sweep = TAU * 0.72;
    let points = (0..=18)
        .map(|index| {
            let angle = start + sweep * index as f32 / 18.0;
            center + Vec2::angled(angle) * radius
        })
        .collect::<Vec<_>>();
    painter.add(Shape::line(points, Stroke::new(1.1, TEXT)));

    let tip = center + Vec2::angled(start) * radius;
    painter.add(Shape::convex_polygon(
        vec![
            tip + Vec2::new(-0.8, -2.0),
            tip + Vec2::new(2.0, -0.5),
            tip + Vec2::new(0.2, 1.4),
        ],
        TEXT,
        Stroke::NONE,
    ));
}

fn main() -> eframe::Result {
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::from_default_env())
        .with_target(false)
        .compact()
        .init();

    let viewport = egui::ViewportBuilder::default()
        .with_app_id("usage-listener")
        .with_inner_size(HOST_SIZE)
        .with_min_inner_size(HOST_SIZE)
        .with_max_inner_size(HOST_SIZE)
        .with_decorations(false)
        .with_resizable(false)
        .with_transparent(false)
        .with_taskbar(false)
        .with_window_level(egui::WindowLevel::AlwaysOnTop);

    eframe::run_native(
        "Codex Usage",
        eframe::NativeOptions {
            viewport,
            renderer: eframe::Renderer::Wgpu,
            ..Default::default()
        },
        Box::new(|cc| Ok(Box::new(UsageWidget::new(cc)))),
    )
}
