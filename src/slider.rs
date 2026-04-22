use cairo::Context;
use std::fs;
use std::process::Command;

#[derive(Clone)]
#[allow(dead_code)]
pub enum SliderKind {
    Brightness,
    Volume,
}

pub struct Slider {
    pub kind: SliderKind,
    pub value: f64,
}

impl Slider {
    pub fn new(kind_str: &str) -> Slider {
        let kind = match kind_str {
            "brightness" => SliderKind::Brightness,
            "volume" => SliderKind::Volume,
            _ => panic!("Unknown slider type: {kind_str}. Expected 'brightness' or 'volume'."),
        };
        let value = match &kind {
            SliderKind::Brightness => read_brightness(),
            SliderKind::Volume => read_volume(),
        };
        Slider { kind, value }
    }

    pub fn set_value(&mut self, fraction: f64) {
        self.value = fraction.clamp(0.0, 1.0);
        match self.kind {
            SliderKind::Brightness => write_brightness(self.value),
            SliderKind::Volume => write_volume(self.value),
        }
    }

    pub fn refresh(&mut self) {
        self.value = match self.kind {
            SliderKind::Brightness => read_brightness(),
            SliderKind::Volume => read_volume(),
        };
    }

    pub fn draw(
        &self,
        c: &Context,
        x: f64,
        y: f64,
        width: f64,
        height: f64,
        radius: f64,
    ) {
        let left = x + radius;
        let right = x + width - radius;
        let top_y = y;
        let bot_y = y + height;

        // Background track
        c.set_source_rgb(0.15, 0.15, 0.15);
        c.new_sub_path();
        c.arc(right - radius, top_y, radius, (-90.0f64).to_radians(), (0.0f64).to_radians());
        c.arc(right - radius, bot_y, radius, (0.0f64).to_radians(), (90.0f64).to_radians());
        c.arc(left + radius, bot_y, radius, (90.0f64).to_radians(), (180.0f64).to_radians());
        c.arc(left + radius, top_y, radius, (180.0f64).to_radians(), (270.0f64).to_radians());
        c.close_path();
        c.fill().unwrap();

        // Fill portion
        let fill_width = (width - radius * 2.0) * self.value + radius * 2.0;
        let fill_right = x + fill_width - radius;

        c.set_source_rgb(1.0, 1.0, 1.0);
        c.new_sub_path();
        c.arc(fill_right.min(right - radius), top_y, radius, (-90.0f64).to_radians(), (0.0f64).to_radians());
        c.arc(fill_right.min(right - radius), bot_y, radius, (0.0f64).to_radians(), (90.0f64).to_radians());
        c.arc(left + radius, bot_y, radius, (90.0f64).to_radians(), (180.0f64).to_radians());
        c.arc(left + radius, top_y, radius, (180.0f64).to_radians(), (270.0f64).to_radians());
        c.close_path();
        c.fill().unwrap();

        // Knob circle at the fill edge
        let knob_x = x + radius + (width - radius * 2.0) * self.value;
        let knob_y = y + height / 2.0;
        let knob_radius = height * 0.45;
        c.set_source_rgb(0.95, 0.95, 0.95);
        c.arc(knob_x, knob_y, knob_radius, 0.0, std::f64::consts::PI * 2.0);
        c.fill().unwrap();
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

fn read_volume() -> f64 {
    let output = Command::new("wpctl")
        .args(["get-volume", "@DEFAULT_AUDIO_SINK@"])
        .output();
    match output {
        Ok(out) => {
            let text = String::from_utf8_lossy(&out.stdout);
            // Format: "Volume: 0.50" or "Volume: 0.50 [MUTED]"
            text.split_whitespace()
                .nth(1)
                .and_then(|v| v.parse::<f64>().ok())
                .unwrap_or(0.5)
        }
        Err(_) => 0.5,
    }
}

fn write_volume(fraction: f64) {
    let pct = format!("{:.0}%", fraction * 100.0);
    let _ = Command::new("wpctl")
        .args(["set-volume", "@DEFAULT_AUDIO_SINK@", &pct])
        .output();
}
