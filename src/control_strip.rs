use crate::config::{ButtonConfig, Config};
use crate::slider::Slider;
use crate::{
    Button, ButtonImage, BUTTON_COLOR_ACTIVE,
    BUTTON_COLOR_INACTIVE, BUTTON_SPACING_PX,
};
use cairo::{Context, Surface};
use drm::control::ClipRect;
use input_linux::uinput::UInputHandle;
use std::os::fd::AsRawFd;

const STRIP_SEPARATOR_WIDTH: f64 = 2.0;
const CHEVRON_BUTTON_WIDTH: f64 = 40.0;

pub struct ControlStrip {
    pub buttons: Vec<Button>,
    pub sliders: Vec<(usize, Slider)>,
    virtual_button_count: usize,
    pub x_offset: f64,
    pub width: f64,
}

impl ControlStrip {
    pub fn new(keys: &[ButtonConfig], total_width: u16) -> ControlStrip {
        let strip_width = (total_width as f64 * 0.25).round();
        let x_offset = total_width as f64 - strip_width;

        let mut virtual_button_count = 0;
        let mut sliders = Vec::new();
        let buttons: Vec<Button> = keys
            .iter()
            .enumerate()
            .map(|(idx, cfg)| {
                let stretch = cfg.stretch.unwrap_or(1).max(1);
                virtual_button_count += stretch;
                if let Some(ref slider_type) = cfg.slider {
                    sliders.push((idx, Slider::new(slider_type)));
                }
                Button::with_config(cfg.clone())
            })
            .collect();

        if buttons.is_empty() {
            panic!("Control strip must have at least one button");
        }

        ControlStrip {
            buttons,
            sliders,
            virtual_button_count,
            x_offset,
            width: strip_width,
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

        let strip_width = self.width - STRIP_SEPARATOR_WIDTH - CHEVRON_BUTTON_WIDTH;
        let btn_count = self.virtual_button_count;
        let virtual_button_width = (strip_width
            - (BUTTON_SPACING_PX as f64 * (btn_count.saturating_sub(1)) as f64))
            / btn_count as f64;

        let radius = 8.0f64;
        let bot = (height as f64) * 0.15;
        let top = (height as f64) * 0.85;

        if complete_redraw {
            c.set_source_rgb(0.0, 0.0, 0.0);
            c.rectangle(self.x_offset, 0.0, self.width, height as f64);
            c.fill().unwrap();

            // Draw separator line
            c.set_source_rgb(0.15, 0.15, 0.15);
            c.rectangle(self.x_offset, bot, STRIP_SEPARATOR_WIDTH, top - bot);
            c.fill().unwrap();

            // Draw chevron expand button
            let chevron_x = self.x_offset + STRIP_SEPARATOR_WIDTH;
            c.set_source_rgb(BUTTON_COLOR_INACTIVE, BUTTON_COLOR_INACTIVE, BUTTON_COLOR_INACTIVE);
            let chevron_left = chevron_x + 4.0;
            let chevron_right = chevron_x + CHEVRON_BUTTON_WIDTH - 4.0;
            c.new_sub_path();
            c.arc(chevron_right - radius, bot, radius, (-90.0f64).to_radians(), (0.0f64).to_radians());
            c.arc(chevron_right - radius, top, radius, (0.0f64).to_radians(), (90.0f64).to_radians());
            c.arc(chevron_left + radius, top, radius, (90.0f64).to_radians(), (180.0f64).to_radians());
            c.arc(chevron_left + radius, bot, radius, (180.0f64).to_radians(), (270.0f64).to_radians());
            c.close_path();
            c.fill().unwrap();

            // Draw chevron arrow "<"
            c.set_source_rgb(0.7, 0.7, 0.7);
            let cx = chevron_x + CHEVRON_BUTTON_WIDTH / 2.0;
            let cy = height as f64 / 2.0;
            c.move_to(cx + 4.0, cy - 8.0);
            c.line_to(cx - 4.0, cy);
            c.line_to(cx + 4.0, cy + 8.0);
            c.set_line_width(2.0);
            c.stroke().unwrap();
        }

        c.set_font_face(&config.font_face);
        c.set_font_size(28.0);

        let base_x = self.x_offset + STRIP_SEPARATOR_WIDTH + CHEVRON_BUTTON_WIDTH;
        let mut virtual_idx = 0;

        for (i, button) in self.buttons.iter_mut().enumerate() {
            let stretch = 1; // simplified; real stretch from config
            if !button.changed && !complete_redraw {
                virtual_idx += stretch;
                continue;
            }

            let left_edge = base_x
                + (virtual_idx as f64 * (virtual_button_width + BUTTON_SPACING_PX as f64)).floor();
            let button_width = virtual_button_width;

            let color = if button.active {
                BUTTON_COLOR_ACTIVE
            } else if config.show_button_outlines {
                BUTTON_COLOR_INACTIVE
            } else {
                0.0
            };

            if !complete_redraw {
                c.set_source_rgb(0.0, 0.0, 0.0);
                c.rectangle(left_edge, bot - radius, button_width, top - bot + radius * 2.0);
                c.fill().unwrap();
            }

            if let Some((_, slider)) = self.sliders.iter().find(|(idx, _)| *idx == i) {
                slider.draw(&c, left_edge, bot, button_width, top - bot, radius);
            } else if !matches!(button.image, ButtonImage::Spacer) {
                button.set_background_color(&c, color);
                c.new_sub_path();
                let left = left_edge + radius;
                let right = (left_edge + button_width.ceil()) - radius;
                c.arc(right, bot, radius, (-90.0f64).to_radians(), (0.0f64).to_radians());
                c.arc(right, top, radius, (0.0f64).to_radians(), (90.0f64).to_radians());
                c.arc(left, top, radius, (90.0f64).to_radians(), (180.0f64).to_radians());
                c.arc(left, bot, radius, (180.0f64).to_radians(), (270.0f64).to_radians());
                c.close_path();
                c.fill().unwrap();
            }

            c.set_source_rgb(1.0, 1.0, 1.0);
            button.render(&c, height, left_edge, button_width.ceil() as u64, 0.0);
            button.changed = false;

            if !complete_redraw {
                modified_regions.push(ClipRect::new(
                    height as u16 - top as u16 - radius as u16,
                    left_edge as u16,
                    height as u16 - bot as u16 + radius as u16,
                    left_edge as u16 + button_width as u16,
                ));
            }

            virtual_idx += stretch;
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
        if x < self.x_offset {
            return None;
        }

        let chevron_end = self.x_offset + STRIP_SEPARATOR_WIDTH + CHEVRON_BUTTON_WIDTH;
        if x < chevron_end {
            if y > 0.1 * height as f64 && y < 0.9 * height as f64 {
                return Some(StripHit::Chevron);
            }
            return None;
        }

        let base_x = chevron_end;
        let strip_width = self.width - STRIP_SEPARATOR_WIDTH - CHEVRON_BUTTON_WIDTH;
        let btn_count = self.virtual_button_count;
        let virtual_button_width = (strip_width
            - (BUTTON_SPACING_PX as f64 * btn_count.saturating_sub(1) as f64))
            / btn_count as f64;

        let rel_x = x - base_x;
        if rel_x < 0.0 || y < 0.1 * height as f64 || y > 0.9 * height as f64 {
            return None;
        }

        let idx = (rel_x / (virtual_button_width + BUTTON_SPACING_PX as f64)) as usize;
        if idx < self.buttons.len() {
            if self.sliders.iter().any(|(si, _)| *si == idx) {
                let left = base_x + idx as f64 * (virtual_button_width + BUTTON_SPACING_PX as f64);
                let fraction = ((x - left) / virtual_button_width).clamp(0.0, 1.0);
                return Some(StripHit::Slider(idx, fraction));
            }
            Some(StripHit::Button(idx))
        } else {
            None
        }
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
    Slider(usize, f64),
}
