use cairo::Context;
use std::fs;
use std::process::Command;
use std::time::{Duration, Instant};

#[derive(Clone)]
pub enum SliderKind {
    Brightness,
    Volume,
}

pub struct Slider {
    pub kind: SliderKind,
    pub value: f64,
    dragging: bool,
    pending_write: Option<f64>,
    last_write: Option<Instant>,
}

const VOLUME_WRITE_INTERVAL: Duration = Duration::from_millis(50);

impl Slider {
    pub fn new(kind: SliderKind) -> Slider {
        let value = match &kind {
            SliderKind::Brightness => read_brightness(),
            SliderKind::Volume => read_volume(),
        };
        Slider { kind, value, dragging: false, pending_write: None, last_write: None }
    }

    pub fn set_value(&mut self, fraction: f64) {
        self.value = fraction.clamp(0.0, 1.0);
        self.dragging = true;
        match self.kind {
            SliderKind::Brightness => write_brightness(self.value),
            SliderKind::Volume => {
                let now = Instant::now();
                let should_write = self.last_write
                    .map_or(true, |t| now.duration_since(t) >= VOLUME_WRITE_INTERVAL);
                if should_write {
                    write_volume_raw(self.value);
                    self.last_write = Some(now);
                    self.pending_write = None;
                } else {
                    self.pending_write = Some(self.value);
                }
            }
        }
    }

    pub fn end_drag(&mut self) {
        if let Some(val) = self.pending_write.take() {
            write_volume_raw(val);
            self.last_write = Some(Instant::now());
        }
        self.dragging = false;
    }

    pub fn refresh(&mut self) {
        if self.dragging {
            return;
        }
        self.value = match self.kind {
            SliderKind::Brightness => read_brightness(),
            SliderKind::Volume => current_volume(),
        };
    }

    /// Draw a full-width slider overlay in the app zone (center area).
    /// The icon is rendered on the left, the track fills the remaining space.
    pub fn draw_overlay(
        &self,
        c: &Context,
        x_offset: f64,
        zone_width: f64,
        height: i32,
        sf_face: Option<&cairo::FontFace>,
    ) {
        let radius = 8.0f64;
        let bot = (height as f64) * 0.15;
        let top = (height as f64) * 0.85;
        let bar_height = top - bot;
        let padding = 12.0;

        // Clear area
        c.set_source_rgb(0.0, 0.0, 0.0);
        c.rectangle(x_offset, 0.0, zone_width, height as f64);
        c.fill().unwrap();

        let icon_area = 56.0;
        let track_left = x_offset + icon_area + padding;
        let track_width = zone_width - icon_area - padding * 2.0;

        // Icon label - use SF Symbol if available
        c.set_source_rgb(0.7, 0.7, 0.7);
        let icon_name = match self.kind {
            SliderKind::Brightness => "brightness_high",
            SliderKind::Volume => "volume_up",
        };
        if let (Some(face), Some(ch)) = (sf_face, crate::config::sf_symbol_char(icon_name)) {
            let prev = c.font_face();
            c.set_font_face(face);
            let target = 26.0;
            c.set_font_size(target);
            let s = ch.to_string();
            let ext = c.text_extents(&s).unwrap();
            if ext.width() > 0.0 && ext.height() > 0.0 {
                let scale = target / ext.width().max(ext.height());
                c.set_font_size(target * scale);
                let ext = c.text_extents(&s).unwrap();
                c.move_to(
                    x_offset + (icon_area / 2.0 - ext.width() / 2.0 - ext.x_bearing()).round(),
                    (height as f64 / 2.0 - ext.height() / 2.0 - ext.y_bearing()).round(),
                );
                c.show_text(&s).unwrap();
            }
            c.set_font_face(&prev);
        } else {
            c.set_font_size(24.0);
            let label = match self.kind {
                SliderKind::Brightness => "\u{2600}",
                SliderKind::Volume => "\u{1F50A}",
            };
            let ext = c.text_extents(label).unwrap();
            c.move_to(
                x_offset + (icon_area / 2.0 - ext.width() / 2.0).round(),
                (height as f64 / 2.0 + ext.height() / 2.0).round(),
            );
            c.show_text(label).unwrap();
        }

        // Background track (rounded rect)
        c.set_source_rgb(0.2, 0.2, 0.2);
        c.new_sub_path();
        let tl = track_left;
        let tr = track_left + track_width;
        c.arc(tr - radius, bot, radius, (-90.0f64).to_radians(), (0.0f64).to_radians());
        c.arc(tr - radius, top, radius, (0.0f64).to_radians(), (90.0f64).to_radians());
        c.arc(tl + radius, top, radius, (90.0f64).to_radians(), (180.0f64).to_radians());
        c.arc(tl + radius, bot, radius, (180.0f64).to_radians(), (270.0f64).to_radians());
        c.close_path();
        c.fill().unwrap();

        // Fill portion
        let fill_w = track_width * self.value;
        let fill_right = tl + fill_w;
        c.set_source_rgb(1.0, 1.0, 1.0);
        c.new_sub_path();
        c.arc(fill_right.max(tl + radius).min(tr - radius), bot, radius, (-90.0f64).to_radians(), (0.0f64).to_radians());
        c.arc(fill_right.max(tl + radius).min(tr - radius), top, radius, (0.0f64).to_radians(), (90.0f64).to_radians());
        c.arc(tl + radius, top, radius, (90.0f64).to_radians(), (180.0f64).to_radians());
        c.arc(tl + radius, bot, radius, (180.0f64).to_radians(), (270.0f64).to_radians());
        c.close_path();
        c.fill().unwrap();

        // Knob
        let knob_x = tl + track_width * self.value;
        let knob_y = bot + bar_height / 2.0;
        let knob_r = bar_height * 0.45;
        c.set_source_rgb(0.95, 0.95, 0.95);
        c.arc(knob_x.max(tl + knob_r).min(tr - knob_r), knob_y, knob_r, 0.0, std::f64::consts::PI * 2.0);
        c.fill().unwrap();
    }

    /// Compute the slider fraction from a touch x position within the overlay.
    pub fn overlay_fraction(x: f64, x_offset: f64, zone_width: f64) -> f64 {
        let icon_area = 56.0;
        let padding = 12.0;
        let track_left = x_offset + icon_area + padding;
        let track_width = zone_width - icon_area - padding * 2.0;
        ((x - track_left) / track_width).clamp(0.0, 1.0)
    }
}

fn find_display_backlight_path() -> Option<String> {
    let backlight_dir = "/sys/class/backlight";
    if let Ok(entries) = fs::read_dir(backlight_dir) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if ["intel_backlight", "gmux_backlight", "apple-panel-bl", "acpi_video0"]
                .iter()
                .any(|s| name.contains(s))
            {
                return Some(entry.path().to_string_lossy().to_string());
            }
        }
    }
    None
}

fn read_brightness() -> f64 {
    if let Some(path) = find_display_backlight_path() {
        let current = fs::read_to_string(format!("{path}/brightness"))
            .ok()
            .and_then(|s| s.trim().parse::<f64>().ok())
            .unwrap_or(0.0);
        let max = fs::read_to_string(format!("{path}/max_brightness"))
            .ok()
            .and_then(|s| s.trim().parse::<f64>().ok())
            .unwrap_or(1.0);
        if max > 0.0 { current / max } else { 0.0 }
    } else {
        0.5
    }
}

fn write_brightness(fraction: f64) {
    if let Some(path) = find_display_backlight_path() {
        let max = fs::read_to_string(format!("{path}/max_brightness"))
            .ok()
            .and_then(|s| s.trim().parse::<f64>().ok())
            .unwrap_or(1.0);
        let value = (fraction * max).round() as u32;
        let _ = fs::write(format!("{path}/brightness"), format!("{value}"));
    }
}

fn find_pipewire_runtime() -> Option<String> {
    if let Ok(entries) = fs::read_dir("/run/user") {
        for entry in entries.flatten() {
            let sock = entry.path().join("pipewire-0");
            if sock.exists() {
                return Some(entry.path().to_string_lossy().to_string());
            }
        }
    }
    None
}

fn wpctl_cmd(args: &[&str]) -> Option<std::process::Output> {
    let mut cmd = Command::new("wpctl");
    cmd.args(args);
    if let Some(dir) = find_pipewire_runtime() {
        cmd.env("XDG_RUNTIME_DIR", dir);
    }
    cmd.output().ok()
}

use std::cell::Cell;

struct AudioCache {
    muted: Cell<bool>,
    volume: Cell<f64>,
    last_poll: Cell<Option<Instant>>,
}

unsafe impl Sync for AudioCache {}

static AUDIO_CACHE: AudioCache = AudioCache {
    muted: Cell::new(false),
    volume: Cell::new(0.5),
    last_poll: Cell::new(None),
};

const AUDIO_POLL_INTERVAL: Duration = Duration::from_millis(2000);

fn poll_audio_state() {
    let now = Instant::now();
    if let Some(last) = AUDIO_CACHE.last_poll.get() {
        if now.duration_since(last) < AUDIO_POLL_INTERVAL {
            return;
        }
    }
    AUDIO_CACHE.last_poll.set(Some(now));

    if let Some(out) = wpctl_cmd(&["get-volume", "@DEFAULT_AUDIO_SINK@"]) {
        let text = String::from_utf8_lossy(&out.stdout);
        AUDIO_CACHE.muted.set(text.contains("[MUTED]"));
        if let Some(vol) = text.split_whitespace().nth(1).and_then(|v| v.parse::<f64>().ok()) {
            AUDIO_CACHE.volume.set(vol);
        }
    }
}

pub fn is_muted() -> bool {
    poll_audio_state();
    AUDIO_CACHE.muted.get()
}

pub fn current_volume() -> f64 {
    poll_audio_state();
    AUDIO_CACHE.volume.get()
}

pub fn force_audio_refresh() {
    AUDIO_CACHE.last_poll.set(None);
}

fn read_volume() -> f64 {
    match wpctl_cmd(&["get-volume", "@DEFAULT_AUDIO_SINK@"]) {
        Some(out) => {
            let text = String::from_utf8_lossy(&out.stdout);
            text.split_whitespace()
                .nth(1)
                .and_then(|v| v.parse::<f64>().ok())
                .unwrap_or(0.5)
        }
        None => 0.5,
    }
}

fn write_volume_raw(fraction: f64) {
    let pct = format!("{:.0}%", fraction * 100.0);
    wpctl_cmd(&["set-volume", "@DEFAULT_AUDIO_SINK@", &pct]);
}

fn write_volume(fraction: f64) {
    write_volume_raw(fraction);
    force_audio_refresh();
}
