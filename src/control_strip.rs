use crate::config::{ButtonConfig, Config};
use crate::slider::SliderKind;
use crate::{
    Button, ButtonImage, BUTTON_COLOR_ACTIVE,
    BUTTON_COLOR_INACTIVE,
};
use cairo::{Context, Surface};
use drm::control::ClipRect;
use input_linux::uinput::UInputHandle;
use input_linux::Key;
use std::os::fd::AsRawFd;

const CHEVRON_WIDTH: f64 = 56.0;
const STRIP_BUTTON_WIDTH: f64 = 130.0;

pub struct ControlStrip {
    pub buttons: Vec<Button>,
    pub slider_triggers: Vec<(usize, SliderKind)>,
    pub x_offset: f64,
    pub width: f64,
    mute_button_idx: Option<usize>,
    volume_slider_idx: Option<usize>,
}

impl ControlStrip {
    pub fn new(keys: &[ButtonConfig], total_width: u16) -> ControlStrip {
        let strip_width = keys.len() as f64 * STRIP_BUTTON_WIDTH + CHEVRON_WIDTH;
        let x_offset = total_width as f64 - strip_width;

        let mut slider_triggers = Vec::new();
        let buttons: Vec<Button> = keys
            .iter()
            .enumerate()
            .map(|(idx, cfg)| {
                if let Some(ref slider_type) = cfg.slider {
                    let kind = match slider_type.as_str() {
                        "brightness" => SliderKind::Brightness,
                        "volume" => SliderKind::Volume,
                        _ => SliderKind::Volume,
                    };
                    slider_triggers.push((idx, kind));
                }
                Button::with_config(cfg.clone())
            })
            .collect();

        if buttons.is_empty() {
            panic!("Control strip must have at least one button");
        }

        let mute_button_idx = keys.iter().enumerate()
            .find(|(_, cfg)| cfg.action.contains(&Key::Mute))
            .map(|(i, _)| i);

        let volume_slider_idx = slider_triggers.iter()
            .find(|(_, k)| matches!(k, SliderKind::Volume))
            .map(|(i, _)| *i);

        ControlStrip {
            buttons,
            slider_triggers,
            x_offset,
            width: strip_width,
            mute_button_idx,
            volume_slider_idx,
        }
    }

    pub fn draw(
        &mut self,
        config: &Config,
        height: i32,
        surface: &Surface,
        complete_redraw: bool,
    ) -> Vec<ClipRect> {
        let c = Context::new(surface).unwrap();
        let mut modified_regions = Vec::new();
        c.translate(height as f64, 0.0);
        c.rotate((90.0f64).to_radians());

        let radius = 8.0f64;
        let bot = (height as f64) * 0.15;
        let top = (height as f64) * 0.85;

        // Chevron is leftmost, buttons come after
        let chevron_left = self.x_offset;
        let buttons_base_x = self.x_offset + CHEVRON_WIDTH;

        if complete_redraw {
            c.set_source_rgb(0.0, 0.0, 0.0);
            c.rectangle(self.x_offset, 0.0, self.width, height as f64);
            c.fill().unwrap();

            // Draw chevron button (rightmost in strip)
            c.set_source_rgb(BUTTON_COLOR_INACTIVE, BUTTON_COLOR_INACTIVE, BUTTON_COLOR_INACTIVE);
            c.new_sub_path();
            let cl = chevron_left + 2.0;
            let cr = chevron_left + CHEVRON_WIDTH - 4.0;
            c.arc(cr - radius, bot, radius, (-90.0f64).to_radians(), (0.0f64).to_radians());
            c.arc(cr - radius, top, radius, (0.0f64).to_radians(), (90.0f64).to_radians());
            c.arc(cl + radius, top, radius, (90.0f64).to_radians(), (180.0f64).to_radians());
            c.arc(cl + radius, bot, radius, (180.0f64).to_radians(), (270.0f64).to_radians());
            c.close_path();
            c.fill().unwrap();

            // Draw ">" arrow - use SF Symbol if available
            c.set_source_rgb(0.7, 0.7, 0.7);
            if let (Some(face), Some(ch)) = (config.sf_symbols_face.as_ref(), crate::config::sf_symbol_char("chevron_left")) {
                c.set_font_face(face);
                let target = 18.0;
                c.set_font_size(target);
                let s = ch.to_string();
                let ext = c.text_extents(&s).unwrap();
                if ext.width() > 0.0 && ext.height() > 0.0 {
                    let scale = target / ext.width().max(ext.height());
                    c.set_font_size(target * scale);
                    let ext = c.text_extents(&s).unwrap();
                    let cx = chevron_left + CHEVRON_WIDTH / 2.0;
                    c.move_to(
                        (cx - ext.width() / 2.0 - ext.x_bearing()).round(),
                        (height as f64 / 2.0 - ext.height() / 2.0 - ext.y_bearing()).round(),
                    );
                    c.show_text(&s).unwrap();
                }
            } else {
                let cx = chevron_left + CHEVRON_WIDTH / 2.0;
                let cy = height as f64 / 2.0;
                c.move_to(cx - 4.0, cy - 8.0);
                c.line_to(cx + 4.0, cy);
                c.line_to(cx - 4.0, cy + 8.0);
                c.set_line_width(2.0);
                c.stroke().unwrap();
            }
        }

        c.set_font_face(&config.font_face);
        c.set_font_size(28.0);

        for (i, button) in self.buttons.iter_mut().enumerate() {
            if !button.changed && !complete_redraw {
                continue;
            }

            let left_edge = buttons_base_x + i as f64 * STRIP_BUTTON_WIDTH;

            let color = if button.active {
                BUTTON_COLOR_ACTIVE
            } else if config.show_button_outlines {
                BUTTON_COLOR_INACTIVE
            } else {
                0.0
            };

            if !complete_redraw {
                c.set_source_rgb(0.0, 0.0, 0.0);
                c.rectangle(left_edge, bot - radius, STRIP_BUTTON_WIDTH, top - bot + radius * 2.0);
                c.fill().unwrap();
            }

            if !matches!(button.image, ButtonImage::Spacer) {
                button.set_background_color(&c, color);
                c.new_sub_path();
                let l = left_edge + 2.0;
                let r = left_edge + STRIP_BUTTON_WIDTH - 2.0;
                c.arc(r - radius, bot, radius, (-90.0f64).to_radians(), (0.0f64).to_radians());
                c.arc(r - radius, top, radius, (0.0f64).to_radians(), (90.0f64).to_radians());
                c.arc(l + radius, top, radius, (90.0f64).to_radians(), (180.0f64).to_radians());
                c.arc(l + radius, bot, radius, (180.0f64).to_radians(), (270.0f64).to_radians());
                c.close_path();
                c.fill().unwrap();
            }

            c.set_source_rgb(1.0, 1.0, 1.0);
            button.render_with_sf(&c, height, left_edge, STRIP_BUTTON_WIDTH.ceil() as u64, 0.0, config.sf_symbols_face.as_ref());
            button.changed = false;

            if !complete_redraw {
                modified_regions.push(ClipRect::new(
                    height as u16 - top as u16 - radius as u16,
                    left_edge as u16,
                    height as u16 - bot as u16 + radius as u16,
                    left_edge as u16 + STRIP_BUTTON_WIDTH as u16,
                ));
            }
        }

        if complete_redraw {
            modified_regions.push(ClipRect::new(
                0,
                self.x_offset as u16,
                height as u16,
                (self.x_offset + self.width) as u16,
            ));
        }

        modified_regions
    }

    pub fn hit(&self, height: u16, x: f64, y: f64) -> Option<StripHit> {
        if x < self.x_offset || y < 0.1 * height as f64 || y > 0.9 * height as f64 {
            return None;
        }

        // Chevron on the left, then buttons
        let chevron_end = self.x_offset + CHEVRON_WIDTH;
        if x < chevron_end {
            return Some(StripHit::Chevron);
        }

        let rel_x = x - chevron_end;
        let idx = (rel_x / STRIP_BUTTON_WIDTH) as usize;
        if idx < self.buttons.len() {
            if self.slider_triggers.iter().any(|(si, _)| *si == idx) {
                return Some(StripHit::SliderTrigger(idx));
            }
            Some(StripHit::Button(idx))
        } else {
            None
        }
    }

    pub fn get_slider_kind(&self, idx: usize) -> Option<SliderKind> {
        self.slider_triggers
            .iter()
            .find(|(si, _)| *si == idx)
            .map(|(_, kind)| kind.clone())
    }

    pub fn set_button_active<F: AsRawFd>(
        &mut self,
        idx: usize,
        active: bool,
        uinput: &mut UInputHandle<F>,
    ) {
        if idx < self.buttons.len() {
            self.buttons[idx].set_active(uinput, active);
        }
    }

    pub fn refresh_dynamic_icons(&mut self) {
        let muted = crate::slider::is_muted();
        let volume = crate::slider::current_volume();

        // Mute button: show muted/unmuted icon
        if let Some(idx) = self.mute_button_idx {
            let icon_name = if muted { "volume_off" } else { "volume_up" };
            self.update_sf_icon(idx, icon_name);
        }

        // Volume slider button: show level-appropriate speaker icon
        if let Some(idx) = self.volume_slider_idx {
            let icon_name = if muted {
                "volume_off"
            } else if volume <= 0.01 {
                "volume_none"
            } else if volume < 0.34 {
                "volume_down"
            } else if volume < 0.67 {
                "volume_medium"
            } else {
                "volume_up"
            };
            self.update_sf_icon(idx, icon_name);
        }
    }

    fn update_sf_icon(&mut self, idx: usize, icon_name: &str) {
        if let Some(ch) = crate::config::sf_symbol_char(icon_name) {
            let needs_update = match &self.buttons[idx].image {
                ButtonImage::SfSymbol(c) => *c != ch,
                _ => false,
            };
            if needs_update {
                self.buttons[idx].image = ButtonImage::SfSymbol(ch);
                self.buttons[idx].changed = true;
            }
        }
    }

    pub fn mark_all_changed(&mut self) {
        for button in &mut self.buttons {
            button.changed = true;
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub enum StripHit {
    Chevron,
    Button(usize),
    SliderTrigger(usize),
}
