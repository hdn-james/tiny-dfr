use anyhow::{anyhow, Result};
use cairo::{Antialias, Context, FontFace, Format, ImageSurface, Surface};
use chrono::{Local, Locale, Timelike, format::{StrftimeItems, Item as ChronoItem}};
use drm::control::ClipRect;
use freedesktop_icons::lookup;
use input::{
    event::{
        device::DeviceEvent,
        keyboard::{KeyState, KeyboardEvent, KeyboardEventTrait},
        touch::{TouchEvent, TouchEventPosition, TouchEventSlot},
        Event, EventTrait,
    },
    Device as InputDevice, Libinput, LibinputInterface,
};
use input_linux::{uinput::UInputHandle, EventKind, Key, SynchronizeKind};
use input_linux_sys::{input_event, input_id, timeval, uinput_setup};
use libc::{c_char, O_ACCMODE, O_RDONLY, O_RDWR, O_WRONLY};
use librsvg_rebind::{prelude::HandleExt, Handle, Rectangle};
use nix::{
    errno::Errno,
    sys::{
        epoll::{Epoll, EpollCreateFlags, EpollEvent, EpollFlags},
        signal::{SigSet, Signal},
        signalfd::{SfdFlags, SignalFd},
    },
};
use privdrop::PrivDrop;
use std::{
    cmp::min,
    collections::HashMap,
    fs::{self, File, OpenOptions},
    os::{
        fd::{AsFd, AsRawFd},
        unix::{fs::OpenOptionsExt, io::OwnedFd},
    },
    panic::{self, AssertUnwindSafe},
    path::{Path, PathBuf},
};
use udev::MonitorBuilder;

mod animation;
mod backlight;
mod config;
mod control_strip;
mod display;
mod fonts;
mod hyprland;
mod mpris;
mod pixel_shift;
mod slider;

use crate::animation::{AnimationKind, AnimationManager};
use crate::config::ConfigManager;
use crate::control_strip::{ControlStrip, StripHit};
use crate::hyprland::HyprlandListener;
use crate::mpris::MprisWatcher;
use crate::slider::Slider;
use backlight::BacklightManager;
use config::{ButtonConfig, Config};
use display::DrmBackend;
use pixel_shift::{PixelShiftManager, PIXEL_SHIFT_WIDTH_PX};

const BUTTON_SPACING_PX: i32 = 16;
const BUTTON_COLOR_INACTIVE: f64 = 0.200;
const BUTTON_COLOR_ACTIVE: f64 = 0.400;
const ESC_COLOR_INACTIVE: f64 = 0.120;
const ICON_SIZE: i32 = 48;
const TIMEOUT_MS: i32 = 10 * 1000;

const ESC_WIDTH_PX: f64 = 110.0;
const ESC_GAP_PX: f64 = 6.0;
const CLOSE_BUTTON_WIDTH: f64 = 72.0;
const CLOSE_GAP_PX: f64 = 4.0;

#[derive(Clone, Copy, PartialEq, Eq)]
enum BatteryState {
    NotCharging,
    Charging,
    Low,
}

struct BatteryImages {
    plain: Vec<Handle>,
    charging: Vec<Handle>,
    bolt: Handle,
}

#[derive(Eq, PartialEq, Copy, Clone)]
enum BatteryIconMode {
    Percentage,
    Icon,
    Both
}

impl BatteryIconMode {
    fn should_draw_icon(self) -> bool {
        self != BatteryIconMode::Percentage
    }
    fn should_draw_text(self) -> bool {
        self != BatteryIconMode::Icon
    }
}

enum ButtonImage {
    Text(String),
    SfSymbol(char),
    Svg(Handle),
    Bitmap(ImageSurface),
    Time(Vec<ChronoItem<'static>>, Locale),
    Battery(String, BatteryIconMode, BatteryImages),
    NowPlaying,
    Spacer,
}

pub struct Button {
    image: ButtonImage,
    changed: bool,
    active: bool,
    action: Vec<Key>,
    pub group: Option<usize>,
}

fn try_load_svg(path: &str) -> Result<ButtonImage> {
    Ok(ButtonImage::Svg(
        Handle::from_file(path).map_err(|_| anyhow!("failed to load image"))?,
    ))
}

fn try_load_png(path: impl AsRef<Path>) -> Result<ButtonImage> {
    let mut file = File::open(path)?;
    let surf = ImageSurface::create_from_png(&mut file)?;
    if surf.height() == ICON_SIZE && surf.width() == ICON_SIZE {
        return Ok(ButtonImage::Bitmap(surf));
    }
    let resized = ImageSurface::create(Format::ARgb32, ICON_SIZE, ICON_SIZE).unwrap();
    let c = Context::new(&resized).unwrap();
    c.scale(
        ICON_SIZE as f64 / surf.width() as f64,
        ICON_SIZE as f64 / surf.height() as f64,
    );
    c.set_source_surface(surf, 0.0, 0.0).unwrap();
    c.set_antialias(Antialias::Best);
    c.paint().unwrap();
    Ok(ButtonImage::Bitmap(resized))
}

fn try_load_image(name: impl AsRef<str>, theme: Option<impl AsRef<str>>) -> Result<ButtonImage> {
    let name = name.as_ref();
    let locations;

    if let Some(theme) = theme {
        let theme = theme.as_ref();
        let candidates = vec![
            lookup(name)
                .with_cache()
                .with_theme(theme)
                .with_size(ICON_SIZE as u16)
                .force_svg()
                .find(),
            lookup(name)
                .with_cache()
                .with_theme(theme)
                .force_svg()
                .find(),
        ];
        locations = candidates.into_iter().flatten().collect();
    } else {
        locations = vec![
            PathBuf::from(format!("/etc/tiny-dfr/{name}.svg")),
            PathBuf::from(format!("/etc/tiny-dfr/{name}.png")),
            PathBuf::from(format!("/usr/share/tiny-dfr/{name}.svg")),
            PathBuf::from(format!("/usr/share/tiny-dfr/{name}.png")),
        ];
    };

    let mut last_err = anyhow!("no suitable icon path was found");

    for location in locations {
        let result = match location.extension().and_then(|s| s.to_str()) {
            Some("png") => try_load_png(&location),
            Some("svg") => try_load_svg(
                location
                    .to_str()
                    .ok_or(anyhow!("image path is not unicode"))?,
            ),
            _ => Err(anyhow!("invalid file extension")),
        };

        match result {
            Ok(image) => return Ok(image),
            Err(err) => {
                last_err = err.context(format!("while loading path {}", location.display()));
            }
        };
    }

    Err(last_err.context(format!("failed loading all possible paths for icon {name}")))
}

fn find_battery_device() -> Option<String> {
    let power_supply_path = "/sys/class/power_supply";
    if let Ok(entries) = fs::read_dir(power_supply_path) {
        for entry in entries.flatten() {
            let dev_path = entry.path();
            let type_path = dev_path.join("type");
            if let Ok(typ) = fs::read_to_string(&type_path) {
                if typ.trim() == "Battery" {
                    if let Some(name) = dev_path.file_name().and_then(|n| n.to_str()) {
                        return Some(name.to_string());
                    }
                }
            }
        }
    }
    None
}

fn get_battery_state(battery: &str) -> (u32, BatteryState) {
    let status_path = format!("/sys/class/power_supply/{}/status", battery);
    let status = fs::read_to_string(&status_path)
        .unwrap_or_else(|_| "Unknown".to_string());

    let capacity = {
        #[cfg(target_arch = "x86_64")]
        {
            let charge_now_path = format!("/sys/class/power_supply/{}/charge_now", battery);
            let charge_full_path = format!("/sys/class/power_supply/{}/charge_full", battery);
            let charge_now = fs::read_to_string(&charge_now_path)
                .ok()
                .and_then(|s| s.trim().parse::<f64>().ok());
            let charge_full = fs::read_to_string(&charge_full_path)
                .ok()
                .and_then(|s| s.trim().parse::<f64>().ok());
            match (charge_now, charge_full) {
                (Some(now), Some(full)) if full > 0.0 => ((now / full) * 100.0).round() as u32,
                _ => 100,
            }
        }
        #[cfg(not(target_arch = "x86_64"))]
        {
            let capacity_path = format!("/sys/class/power_supply/{}/capacity", battery);
            fs::read_to_string(&capacity_path)
                .ok()
                .and_then(|s| s.trim().parse::<u32>().ok())
                .unwrap_or(100)
        }
    };

    let status = match status.trim() {
        "Charging" | "Full" => BatteryState::Charging,
        "Discharging" if capacity < 10 => BatteryState::Low,
        _ => BatteryState::NotCharging,
    };
    (capacity, status)
}

impl Button {
    pub fn with_config(cfg: ButtonConfig) -> Button {
        let group = cfg.group;
        let mut btn = if let Some(text) = cfg.text {
            Button::new_text(text, cfg.action)
        } else if let Some(icon) = cfg.icon {
            if let Some(ch) = config::sf_symbol_char(&icon) {
                Button {
                    action: cfg.action,
                    active: false,
                    changed: false,
                    image: ButtonImage::SfSymbol(ch),
                    group: None,
                }
            } else {
                Button::new_icon(&icon, cfg.theme, cfg.action)
            }
        } else if let Some(time) = cfg.time {
            Button::new_time(cfg.action, &time, cfg.locale.as_deref())
        } else if let Some(battery_mode) = cfg.battery {
            if let Some(battery) = find_battery_device() {
                Button::new_battery(cfg.action, battery, battery_mode, cfg.theme)
            } else {
                Button::new_text("Battery N/A".to_string(), cfg.action)
            }
        } else {
            Button::new_spacer()
        };
        btn.group = group;
        btn
    }
    fn new_spacer() -> Button {
        Button {
            action: vec![],
            active: false,
            changed: false,
            image: ButtonImage::Spacer,
            group: None,
        }
    }
    fn new_spacer_with_action(action: Vec<Key>) -> Button {
        Button {
            action,
            active: false,
            changed: false,
            image: ButtonImage::Spacer,
            group: None,
        }
    }
    pub fn new_text(text: String, action: Vec<Key>) -> Button {
        Button {
            action,
            active: false,
            changed: false,
            image: ButtonImage::Text(text),
            group: None,
        }
    }
    fn new_icon(path: impl AsRef<str>, theme: Option<impl AsRef<str>>, action: Vec<Key>) -> Button {
        let image = try_load_image(path, theme).expect("failed to load icon");
        Button {
            action,
            image,
            active: false,
            changed: false,
            group: None,
        }
    }
    fn load_battery_image(icon: &str, theme: Option<impl AsRef<str>>) -> Handle {
        if let ButtonImage::Svg(svg) = try_load_image(icon, theme).unwrap() {
            return svg;
        }
        panic!("failed to load icon");
    }
    fn new_battery(action: Vec<Key>, battery: String, battery_mode: String, theme: Option<impl AsRef<str>>) -> Button {
        let bolt = Self::load_battery_image("bolt", theme.as_ref());
        let mut plain = Vec::new();
        let mut charging = Vec::new();
        for icon in [
            "battery_0_bar", "battery_1_bar", "battery_2_bar", "battery_3_bar",
            "battery_4_bar", "battery_5_bar", "battery_6_bar", "battery_full",
        ] {
            plain.push(Self::load_battery_image(icon, theme.as_ref()));
        }
        for icon in [
            "battery_charging_20", "battery_charging_30", "battery_charging_50",
            "battery_charging_60", "battery_charging_80",
            "battery_charging_90", "battery_charging_full",
        ] {
            charging.push(Self::load_battery_image(icon, theme.as_ref()));
        }
        let battery_mode = match battery_mode.as_str() {
            "icon" => BatteryIconMode::Icon,
            "percentage" => BatteryIconMode::Percentage,
            "both" => BatteryIconMode::Both,
            _ => panic!("invalid battery mode, accepted modes: icon, percentage, both"),
        };
        Button {
            action,
            active: false,
            changed: false,
            image: ButtonImage::Battery(battery, battery_mode, BatteryImages {
                plain, bolt, charging
            }),
            group: None,
        }
    }

    fn new_time(action: Vec<Key>, format: &str, locale_str: Option<&str>) -> Button {
        let format_str = if format == "24hr" {
            "%H:%M    %a %-e %b"
        } else if format == "12hr" {
            "%-l:%M %p    %a %-e %b"
        } else {
            format
        };

        let format_items = match StrftimeItems::new(format_str).parse_to_owned() {
            Ok(s) => s,
            Err(e) => panic!("Invalid time format, consult the configuration file for examples of correct ones: {e:?}"),
        };

        let locale = locale_str.and_then(|l| Locale::try_from(l).ok()).unwrap_or(Locale::POSIX);
        Button {
            action,
            active: false,
            changed: false,
            image: ButtonImage::Time(format_items, locale),
            group: None,
        }
    }

    pub fn new_now_playing() -> Button {
        Button {
            action: vec![Key::PlayPause],
            active: false,
            changed: true,
            image: ButtonImage::NowPlaying,
            group: None,
        }
    }

    fn needs_faster_refresh(&self) -> bool {
        match &self.image {
            ButtonImage::Time(items, _) =>
                items.iter().any(|item| {
                    use chrono::format::{Item, Numeric};
                    match item {
                        Item::Numeric(Numeric::Second, _) |
                        Item::Numeric(Numeric::Nanosecond, _) |
                        Item::Numeric(Numeric::Timestamp, _) => true,
                        _ => false,
                    }
                }),
            _ => false,
        }
    }
    pub fn render(
        &self,
        c: &Context,
        height: i32,
        button_left_edge: f64,
        button_width: u64,
        y_shift: f64,
    ) {
        self.render_with_sf(c, height, button_left_edge, button_width, y_shift, None)
    }
    pub fn render_with_sf(
        &self,
        c: &Context,
        height: i32,
        button_left_edge: f64,
        button_width: u64,
        y_shift: f64,
        sf_face: Option<&FontFace>,
    ) {
        match &self.image {
            ButtonImage::SfSymbol(ch) => {
                if let Some(face) = sf_face {
                    let prev_face = c.font_face();
                    c.set_font_face(face);
                    let size = ICON_SIZE as f64 * 0.65;
                    c.set_font_size(size);
                    let s: String = ch.to_string();
                    let extents = c.text_extents(&s).unwrap();
                    if extents.width() > 0.0 && extents.height() > 0.0 {
                        c.move_to(
                            button_left_edge + (button_width as f64 / 2.0 - extents.width() / 2.0 - extents.x_bearing()).round(),
                            y_shift + (height as f64 / 2.0 - extents.height() / 2.0 - extents.y_bearing()).round(),
                        );
                        let _ = c.show_text(&s);
                    }
                    c.set_font_face(&prev_face);
                }
            }
            ButtonImage::Text(text) => {
                let extents = c.text_extents(text).unwrap();
                c.move_to(
                    button_left_edge + (button_width as f64 / 2.0 - extents.width() / 2.0).round(),
                    y_shift + (height as f64 / 2.0 + extents.height() / 2.0).round(),
                );
                c.show_text(text).unwrap();
            }
            ButtonImage::Svg(svg) => {
                let x =
                    button_left_edge + (button_width as f64 / 2.0 - (ICON_SIZE / 2) as f64).round();
                let y = y_shift + ((height as f64 - ICON_SIZE as f64) / 2.0).round();

                svg.render_document(c, &Rectangle::new(x, y, ICON_SIZE as f64, ICON_SIZE as f64))
                    .unwrap();
            }
            ButtonImage::Bitmap(surf) => {
                let x =
                    button_left_edge + (button_width as f64 / 2.0 - (ICON_SIZE / 2) as f64).round();
                let y = y_shift + ((height as f64 - ICON_SIZE as f64) / 2.0).round();
                c.set_source_surface(surf, x, y).unwrap();
                c.rectangle(x, y, ICON_SIZE as f64, ICON_SIZE as f64);
                c.fill().unwrap();
            }
            ButtonImage::Time(format, locale) => {
                let current_time = Local::now();
                let formatted_time = current_time.format_localized_with_items(format.iter(), *locale).to_string();
                let time_extents = c.text_extents(&formatted_time).unwrap();
                c.move_to(
                    button_left_edge + (button_width as f64 / 2.0 - time_extents.width() / 2.0).round(),
                    y_shift + (height as f64 / 2.0 + time_extents.height() / 2.0).round()
                );
                c.show_text(&formatted_time).unwrap();
            }
            ButtonImage::Battery(battery, battery_mode, icons) => {
                let (capacity, state) = get_battery_state(battery);
                let icon = if battery_mode.should_draw_icon() {
                    Some(match state {
                        BatteryState::Charging => match capacity {
                            0..=20 => &icons.charging[0],
                            21..=30 => &icons.charging[1],
                            31..=50 => &icons.charging[2],
                            51..=60 => &icons.charging[3],
                            61..=80 => &icons.charging[4],
                            81..=99 => &icons.charging[5],
                            _ => &icons.charging[6],
                        },
                        _ => match capacity {
                            0 => &icons.plain[0],
                            1..=20 => &icons.plain[1],
                            21..=30 => &icons.plain[2],
                            31..=50 => &icons.plain[3],
                            51..=60 => &icons.plain[4],
                            61..=80 => &icons.plain[5],
                            81..=99 => &icons.plain[6],
                            _ => &icons.plain[7],
                        },
                    })
                } else if state == BatteryState::Charging {
                    Some(&icons.bolt)
                } else {
                    None
                };
                let percent_str = format!("{:.0}%", capacity);
                let extents = c.text_extents(&percent_str).unwrap();
                let mut width = extents.width();
                let mut text_offset = 0;
                if let Some(svg) = icon {
                    if !battery_mode.should_draw_text() {
                        width = ICON_SIZE as f64;
                    } else {
                        width += ICON_SIZE as f64;
                    }
                    text_offset = ICON_SIZE;
                    let x =
                        button_left_edge + (button_width as f64 / 2.0 - width / 2.0).round();
                    let y = y_shift + ((height as f64 - ICON_SIZE as f64) / 2.0).round();

                    svg.render_document(c, &Rectangle::new(x, y, ICON_SIZE as f64, ICON_SIZE as f64))
                        .unwrap();
                }
                if battery_mode.should_draw_text() {
                    c.move_to(
                        button_left_edge + (button_width as f64 / 2.0 - width / 2.0 + text_offset as f64).round(),
                        y_shift + (height as f64 / 2.0 + extents.height() / 2.0).round(),
                    );
                    c.show_text(&percent_str).unwrap();
                }
            }
            ButtonImage::NowPlaying | ButtonImage::Spacer => (),
        }
    }
    pub fn set_active<F>(&mut self, uinput: &mut UInputHandle<F>, active: bool)
    where
        F: AsRawFd,
    {
        if self.active != active {
            self.active = active;
            self.changed = true;

            toggle_keys(uinput, &self.action, active as i32);
        }
    }
    pub fn set_background_color(&self, c: &Context, color: f64) {
        if let ButtonImage::Battery(battery, _, _) = &self.image {
            let (_, state) = get_battery_state(battery);
            match state {
                BatteryState::NotCharging => c.set_source_rgb(color, color, color),
                BatteryState::Charging => c.set_source_rgb(0.0, color, 0.0),
                BatteryState::Low => c.set_source_rgb(color, 0.0, 0.0),
            }
        } else {
            c.set_source_rgb(color, color, color);
        }
    }
}

// Whether this Touch Bar has no physical Esc key (width >= 2170)
fn has_virtual_esc(width: u16) -> bool {
    width >= 2170
}

#[derive(Default)]
pub struct FunctionLayer {
    displays_time: bool,
    displays_battery: bool,
    pub buttons: Vec<(usize, Button)>,
    virtual_button_count: usize,
    faster_refresh: bool,
}

impl FunctionLayer {
    pub fn with_config(cfg: Vec<ButtonConfig>) -> FunctionLayer {
        if cfg.is_empty() {
            panic!("Invalid configuration, layer has 0 buttons");
        }

        let mut virtual_button_count = 0;
        let displays_time = cfg.iter().any(|cfg| cfg.time.is_some());
        let displays_battery = cfg.iter().any(|cfg| cfg.battery.is_some());
        let buttons = cfg
            .into_iter()
            .scan(&mut virtual_button_count, |state, cfg| {
                let i = **state;
                let mut stretch = cfg.stretch.unwrap_or(1);
                if stretch < 1 {
                    println!("Stretch value must be at least 1, setting to 1.");
                    stretch = 1;
                }
                **state += stretch;
                Some((i, Button::with_config(cfg)))
            })
            .collect::<Vec<_>>();
        let faster_refresh = buttons.iter().any(|(_, b)| b.needs_faster_refresh());
        FunctionLayer {
            displays_time,
            displays_battery,
            buttons,
            virtual_button_count,
            faster_refresh,
        }
    }

    fn draw(
        &mut self,
        config: &Config,
        width: i32,
        height: i32,
        surface: &Surface,
        pixel_shift: (f64, f64),
        complete_redraw: bool,
        app_zone_width: f64,
        app_zone_offset: f64,
        now_playing: Option<&mpris::NowPlaying>,
    ) -> Vec<ClipRect> {
        let c = Context::new(surface).unwrap();
        let mut modified_regions = if complete_redraw {
            vec![ClipRect::new(0, 0, height as u16, width as u16)]
        } else {
            Vec::new()
        };
        c.translate(height as f64, 0.0);
        c.rotate((90.0f64).to_radians());
        let pixel_shift_width = if config.enable_pixel_shift {
            PIXEL_SHIFT_WIDTH_PX
        } else {
            0
        };

        let effective_width = app_zone_width as i32 - pixel_shift_width as i32;
        let virtual_button_width = (effective_width
            - (BUTTON_SPACING_PX * (self.virtual_button_count - 1) as i32))
            as f64
            / self.virtual_button_count as f64;
        let radius = 8.0f64;
        let bot = (height as f64) * 0.15;
        let top = (height as f64) * 0.85;
        let (pixel_shift_x, pixel_shift_y) = pixel_shift;

        if complete_redraw {
            c.set_source_rgb(0.0, 0.0, 0.0);
            c.rectangle(app_zone_offset, 0.0, app_zone_width, height as f64);
            c.fill().unwrap();
        }
        c.set_font_face(&config.font_face);
        c.set_font_size(32.0);

        // Render Now Playing overlay if media is active
        if let Some(np) = now_playing {
            if complete_redraw {
                self.draw_now_playing(&c, np, app_zone_offset, app_zone_width, height, bot, top, radius);
                return modified_regions;
            }
        }

        for i in 0..self.buttons.len() {
            let end = if i + 1 < self.buttons.len() {
                self.buttons[i + 1].0
            } else {
                self.virtual_button_count
            };
            let (start, button) = &mut self.buttons[i];
            let start = *start;

            if !button.changed && !complete_redraw {
                continue;
            };

            let left_edge = app_zone_offset
                + (start as f64 * (virtual_button_width + BUTTON_SPACING_PX as f64)).floor()
                + pixel_shift_x
                + (pixel_shift_width / 2) as f64;

            let button_width = virtual_button_width
                + ((end - start - 1) as f64 * (virtual_button_width + BUTTON_SPACING_PX as f64))
                    .floor();

            let color = if button.active {
                BUTTON_COLOR_ACTIVE
            } else if config.show_button_outlines {
                BUTTON_COLOR_INACTIVE
            } else {
                0.0
            };
            if !complete_redraw {
                c.set_source_rgb(0.0, 0.0, 0.0);
                c.rectangle(
                    left_edge,
                    bot - radius,
                    button_width,
                    top - bot + radius * 2.0,
                );
                c.fill().unwrap();
            }
            if !matches!(button.image, ButtonImage::Spacer) {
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
            button.render(
                &c,
                height,
                left_edge,
                button_width.ceil() as u64,
                pixel_shift_y,
            );

            button.changed = false;

            if !complete_redraw {
                modified_regions.push(ClipRect::new(
                    height as u16 - top as u16 - radius as u16,
                    left_edge as u16,
                    height as u16 - bot as u16 + radius as u16,
                    left_edge as u16 + button_width as u16,
                ));
            }
        }

        modified_regions
    }

    fn draw_now_playing(
        &self,
        c: &Context,
        np: &mpris::NowPlaying,
        x_offset: f64,
        zone_width: f64,
        height: i32,
        bot: f64,
        top: f64,
        radius: f64,
    ) {
        let mid_y = height as f64 / 2.0;

        // Draw media control buttons: prev | play/pause | next
        let btn_width = 60.0;
        let spacing = 8.0;
        let controls_width = btn_width * 3.0 + spacing * 2.0;
        let text_area_width = zone_width - controls_width - spacing * 2.0;

        // Now playing text area
        c.set_source_rgb(BUTTON_COLOR_INACTIVE, BUTTON_COLOR_INACTIVE, BUTTON_COLOR_INACTIVE);
        let text_left = x_offset + spacing;
        c.new_sub_path();
        c.arc(text_left + text_area_width - radius, bot, radius, (-90.0f64).to_radians(), 0.0f64.to_radians());
        c.arc(text_left + text_area_width - radius, top, radius, 0.0f64.to_radians(), 90.0f64.to_radians());
        c.arc(text_left + radius, top, radius, 90.0f64.to_radians(), 180.0f64.to_radians());
        c.arc(text_left + radius, bot, radius, 180.0f64.to_radians(), 270.0f64.to_radians());
        c.close_path();
        c.fill().unwrap();

        c.set_source_rgb(1.0, 1.0, 1.0);
        c.set_font_size(24.0);

        let display_text = if np.artist.is_empty() {
            np.title.clone()
        } else {
            format!("{} — {}", np.title, np.artist)
        };

        let max_text_width = text_area_width - 20.0;
        let truncated = truncate_text(c, &display_text, max_text_width);

        let extents = c.text_extents(&truncated).unwrap();
        c.move_to(
            text_left + (text_area_width / 2.0 - extents.width() / 2.0).round(),
            (mid_y + extents.height() / 2.0).round(),
        );
        c.show_text(&truncated).unwrap();

        // Control buttons
        let controls_left = x_offset + text_area_width + spacing * 2.0;
        let btn_labels = ["⏮", if np.playing { "⏸" } else { "▶" }, "⏭"];
        for (i, label) in btn_labels.iter().enumerate() {
            let bx = controls_left + i as f64 * (btn_width + spacing);
            c.set_source_rgb(BUTTON_COLOR_INACTIVE, BUTTON_COLOR_INACTIVE, BUTTON_COLOR_INACTIVE);
            c.new_sub_path();
            c.arc(bx + btn_width - radius, bot, radius, (-90.0f64).to_radians(), 0.0f64.to_radians());
            c.arc(bx + btn_width - radius, top, radius, 0.0f64.to_radians(), 90.0f64.to_radians());
            c.arc(bx + radius, top, radius, 90.0f64.to_radians(), 180.0f64.to_radians());
            c.arc(bx + radius, bot, radius, 180.0f64.to_radians(), 270.0f64.to_radians());
            c.close_path();
            c.fill().unwrap();

            c.set_source_rgb(1.0, 1.0, 1.0);
            c.set_font_size(28.0);
            let ext = c.text_extents(label).unwrap();
            c.move_to(
                bx + (btn_width / 2.0 - ext.width() / 2.0).round(),
                (mid_y + ext.height() / 2.0).round(),
            );
            c.show_text(label).unwrap();
        }
    }

    fn hit(&self, zone_width: f64, zone_offset: f64, height: u16, x: f64, y: f64, i: Option<usize>) -> Option<usize> {
        if x < zone_offset || x > zone_offset + zone_width {
            return None;
        }
        let rel_x = x - zone_offset;
        let virtual_button_width =
            (zone_width as i32 - (BUTTON_SPACING_PX * (self.virtual_button_count - 1) as i32)) as f64
                / self.virtual_button_count as f64;

        let i = i.unwrap_or_else(|| {
            let virtual_i = (rel_x / (zone_width / self.virtual_button_count as f64)) as usize;
            self.buttons
                .iter()
                .position(|(start, _)| *start > virtual_i)
                .unwrap_or(self.buttons.len())
                .saturating_sub(1)
        });
        if i >= self.buttons.len() {
            return None;
        }

        let start = self.buttons[i].0;
        let end = if i + 1 < self.buttons.len() {
            self.buttons[i + 1].0
        } else {
            self.virtual_button_count
        };

        let left_edge = zone_offset + (start as f64 * (virtual_button_width + BUTTON_SPACING_PX as f64)).floor();

        let button_width = virtual_button_width
            + ((end - start - 1) as f64 * (virtual_button_width + BUTTON_SPACING_PX as f64))
                .floor();

        if x < left_edge
            || x > (left_edge + button_width)
            || y < 0.1 * height as f64
            || y > 0.9 * height as f64
        {
            return None;
        }

        Some(i)
    }
}

fn truncate_text(c: &Context, text: &str, max_width: f64) -> String {
    let extents = c.text_extents(text).unwrap();
    if extents.width() <= max_width {
        return text.to_string();
    }
    let mut result = text.to_string();
    while !result.is_empty() {
        result.pop();
        let candidate = format!("{result}…");
        let ext = c.text_extents(&candidate).unwrap();
        if ext.width() <= max_width {
            return candidate;
        }
    }
    "…".to_string()
}

fn draw_esc_key(
    config: &Config,
    surface: &Surface,
    height: i32,
    active: bool,
) -> Vec<ClipRect> {
    let c = Context::new(surface).unwrap();
    c.translate(height as f64, 0.0);
    c.rotate((90.0f64).to_radians());

    let radius = 8.0f64;
    let bot = (height as f64) * 0.15;
    let top = (height as f64) * 0.85;
    let left = 6.0;
    let right = ESC_WIDTH_PX - 4.0;

    c.set_source_rgb(0.0, 0.0, 0.0);
    c.rectangle(0.0, 0.0, ESC_WIDTH_PX, height as f64);
    c.fill().unwrap();

    let color = if active { BUTTON_COLOR_ACTIVE } else { ESC_COLOR_INACTIVE };
    c.set_source_rgb(color, color, color);
    c.new_sub_path();
    c.arc(right - radius, bot, radius, (-90.0f64).to_radians(), (0.0f64).to_radians());
    c.arc(right - radius, top, radius, (0.0f64).to_radians(), (90.0f64).to_radians());
    c.arc(left + radius, top, radius, (90.0f64).to_radians(), (180.0f64).to_radians());
    c.arc(left + radius, bot, radius, (180.0f64).to_radians(), (270.0f64).to_radians());
    c.close_path();
    c.fill().unwrap();

    c.set_source_rgb(0.75, 0.75, 0.75);
    if let (Some(face), Some(ch)) = (config.sf_symbols_face.as_ref(), crate::config::sf_symbol_char("escape")) {
        c.set_font_face(face);
        c.set_font_size(28.0);
        let s = ch.to_string();
        let extents = c.text_extents(&s).unwrap();
        c.move_to(
            (ESC_WIDTH_PX / 2.0 - extents.width() / 2.0 - extents.x_bearing()).round(),
            (height as f64 / 2.0 - extents.height() / 2.0 - extents.y_bearing()).round(),
        );
        c.show_text(&s).unwrap();
    } else {
        c.set_font_face(&config.font_face);
        c.set_font_size(28.0);
        let extents = c.text_extents("esc").unwrap();
        c.move_to(
            (ESC_WIDTH_PX / 2.0 - extents.width() / 2.0).round(),
            (height as f64 / 2.0 + extents.height() / 2.0).round(),
        );
        c.show_text("esc").unwrap();
    }

    vec![ClipRect::new(0, 0, height as u16, ESC_WIDTH_PX as u16)]
}

fn draw_close_button(
    config: &Config,
    surface: &Surface,
    height: i32,
    x_start: f64,
    active: bool,
) -> Vec<ClipRect> {
    let c = Context::new(surface).unwrap();
    c.translate(height as f64, 0.0);
    c.rotate((90.0f64).to_radians());

    let radius = 8.0f64;
    let bot = (height as f64) * 0.15;
    let top = (height as f64) * 0.85;
    let left = x_start + 4.0;
    let right = x_start + CLOSE_BUTTON_WIDTH - 4.0;

    c.set_source_rgb(0.0, 0.0, 0.0);
    c.rectangle(x_start, 0.0, CLOSE_BUTTON_WIDTH, height as f64);
    c.fill().unwrap();

    let color = if active { BUTTON_COLOR_ACTIVE } else { BUTTON_COLOR_INACTIVE };
    c.set_source_rgb(color, color, color);
    c.new_sub_path();
    c.arc(right - radius, bot, radius, (-90.0f64).to_radians(), (0.0f64).to_radians());
    c.arc(right - radius, top, radius, (0.0f64).to_radians(), (90.0f64).to_radians());
    c.arc(left + radius, top, radius, (90.0f64).to_radians(), (180.0f64).to_radians());
    c.arc(left + radius, bot, radius, (180.0f64).to_radians(), (270.0f64).to_radians());
    c.close_path();
    c.fill().unwrap();

    // Draw "×" symbol - use SF Symbol if available
    c.set_source_rgb(0.85, 0.85, 0.85);
    if let (Some(face), Some(ch)) = (config.sf_symbols_face.as_ref(), config::sf_symbol_char("xmark")) {
        c.set_font_face(face);
        let target = 22.0;
        c.set_font_size(target);
        let s = ch.to_string();
        let extents = c.text_extents(&s).unwrap();
        if extents.width() > 0.0 && extents.height() > 0.0 {
            let scale = target / extents.width().max(extents.height());
            c.set_font_size(target * scale);
            let extents = c.text_extents(&s).unwrap();
            c.move_to(
                (x_start + CLOSE_BUTTON_WIDTH / 2.0 - extents.width() / 2.0 - extents.x_bearing()).round(),
                (height as f64 / 2.0 - extents.height() / 2.0 - extents.y_bearing()).round(),
            );
            c.show_text(&s).unwrap();
        }
    } else {
        c.set_font_face(&config.font_face);
        c.set_font_size(28.0);
        let extents = c.text_extents("\u{00D7}").unwrap();
        c.move_to(
            (x_start + CLOSE_BUTTON_WIDTH / 2.0 - extents.width() / 2.0).round(),
            (height as f64 / 2.0 + extents.height() / 2.0).round(),
        );
        c.show_text("\u{00D7}").unwrap();
    }

    vec![ClipRect::new(0, x_start as u16, height as u16, (x_start + CLOSE_BUTTON_WIDTH) as u16)]
}

struct Interface;

impl LibinputInterface for Interface {
    fn open_restricted(&mut self, path: &Path, flags: i32) -> Result<OwnedFd, i32> {
        let mode = flags & O_ACCMODE;

        OpenOptions::new()
            .custom_flags(flags)
            .read(mode == O_RDONLY || mode == O_RDWR)
            .write(mode == O_WRONLY || mode == O_RDWR)
            .open(path)
            .map(|file| file.into())
            .map_err(|err| err.raw_os_error().unwrap())
    }
    fn close_restricted(&mut self, fd: OwnedFd) {
        _ = File::from(fd);
    }
}

fn emit<F>(uinput: &mut UInputHandle<F>, ty: EventKind, code: u16, value: i32)
where
    F: AsRawFd,
{
    uinput
        .write(&[input_event {
            value,
            type_: ty as u16,
            code,
            time: timeval {
                tv_sec: 0,
                tv_usec: 0,
            },
        }])
        .unwrap();
}

fn toggle_keys<F>(uinput: &mut UInputHandle<F>, codes: &Vec<Key>, value: i32)
where
    F: AsRawFd,
{
    if codes.is_empty() {
        return;
    }
    for kc in codes {
        emit(uinput, EventKind::Key, *kc as u16, value);
    }
    emit(
        uinput,
        EventKind::Synchronize,
        SynchronizeKind::Report as u16,
        0,
    );
}

#[derive(Clone, Copy, PartialEq)]
enum TouchBarMode {
    Normal,
    SliderOverlay,
    ExpandedStrip,
}

#[derive(Clone, Copy)]
enum TouchTarget {
    Esc,
    Close,
    AppZone(usize, usize),
    Strip(StripHit),
    SliderDrag,
    ExpandedStrip(usize),
}

fn setup_pipewire_access() {
    // Make PipeWire socket reachable by adding traverse permission (o+x)
    // on /run/user/<uid>/ before dropping to nobody. The socket itself is
    // world-writable; only the directory blocks traversal.
    let run_user = Path::new("/run/user");
    if !run_user.exists() {
        return;
    }
    let Ok(entries) = fs::read_dir(run_user) else { return };
    for entry in entries.flatten() {
        let sock = entry.path().join("pipewire-0");
        if sock.exists() {
            let dir = entry.path();
            let result = std::process::Command::new("chmod")
                .args(["o+x", &dir.to_string_lossy()])
                .output();
            match result {
                Ok(out) if out.status.success() => {
                    println!("Added traverse permission on {} for PipeWire access", dir.display());
                }
                _ => {
                    println!("Could not chmod {}, volume control may not work", dir.display());
                }
            }
        }
    }
}

enum ExpandedHit {
    Close,
    Button(usize),
}

struct ExpandedHitRegion {
    x_start: f64,
    x_end: f64,
    hit: ExpandedHit,
}

fn draw_grouped_expanded(
    config: &Config,
    layer: &mut FunctionLayer,
    surface: &Surface,
    width: i32,
    height: i32,
    x_offset: f64,
    close_active: bool,
    complete_redraw: bool,
) -> Vec<ExpandedHitRegion> {
    let c = match Context::new(surface) {
        Ok(c) => c,
        Err(_) => return Vec::new(),
    };
    c.translate(height as f64, 0.0);
    c.rotate((90.0f64).to_radians());

    let zone_width = width as f64 - x_offset;
    let radius = 8.0f64;
    let bot = (height as f64) * 0.15;
    let top = (height as f64) * 0.85;
    let group_gap = 8.0;

    if complete_redraw {
        c.set_source_rgb(0.0, 0.0, 0.0);
        c.rectangle(x_offset, 0.0, zone_width, height as f64);
        let _ = c.fill();
    }

    // Build groups from button.group field (preserving order)
    let mut groups: Vec<Vec<usize>> = Vec::new();
    let mut group_ids: Vec<usize> = Vec::new();
    for (i, (_, button)) in layer.buttons.iter().enumerate() {
        let gid = button.group.unwrap_or(i + 1000);
        if let Some(pos) = group_ids.iter().position(|&id| id == gid) {
            groups[pos].push(i);
        } else {
            group_ids.push(gid);
            groups.push(vec![i]);
        }
    }

    let close_btn_width = 64.0;
    let total_buttons: usize = groups.iter().map(|g| g.len()).sum();
    let num_gaps = groups.len(); // gaps: after close, between each group
    let total_gap_space = num_gaps as f64 * group_gap;
    let available = zone_width - close_btn_width - total_gap_space;
    let btn_width = available / total_buttons as f64;

    let mut hit_regions: Vec<ExpandedHitRegion> = Vec::new();
    let mut current_x = x_offset;

    // Close button
    if complete_redraw {
        let color = if close_active { BUTTON_COLOR_ACTIVE } else { BUTTON_COLOR_INACTIVE };
        c.set_source_rgb(color, color, color);
        c.new_sub_path();
        let gl = current_x + 2.0;
        let gr = current_x + close_btn_width - 2.0;
        c.arc(gr - radius, bot, radius, (-90.0f64).to_radians(), (0.0f64).to_radians());
        c.arc(gr - radius, top, radius, (0.0f64).to_radians(), (90.0f64).to_radians());
        c.arc(gl + radius, top, radius, (90.0f64).to_radians(), (180.0f64).to_radians());
        c.arc(gl + radius, bot, radius, (180.0f64).to_radians(), (270.0f64).to_radians());
        c.close_path();
        let _ = c.fill();

        c.set_source_rgb(0.85, 0.85, 0.85);
        if let (Some(face), Some(ch)) = (config.sf_symbols_face.as_ref(), config::sf_symbol_char("xmark")) {
            c.set_font_face(face);
            let target = 22.0;
            c.set_font_size(target);
            let s = ch.to_string();
            let ext = c.text_extents(&s).unwrap();
            if ext.width() > 0.0 && ext.height() > 0.0 {
                let scale = target / ext.width().max(ext.height());
                c.set_font_size(target * scale);
                let ext = c.text_extents(&s).unwrap();
                c.move_to(
                    (current_x + close_btn_width / 2.0 - ext.width() / 2.0 - ext.x_bearing()).round(),
                    (height as f64 / 2.0 - ext.height() / 2.0 - ext.y_bearing()).round(),
                );
                let _ = c.show_text(&s);
            }
        } else {
            c.set_font_face(&config.font_face);
            c.set_font_size(28.0);
            let ext = c.text_extents("\u{00D7}").unwrap();
            c.move_to(
                (current_x + close_btn_width / 2.0 - ext.width() / 2.0).round(),
                (height as f64 / 2.0 + ext.height() / 2.0).round(),
            );
            let _ = c.show_text("\u{00D7}");
        }
    }
    hit_regions.push(ExpandedHitRegion {
        x_start: current_x,
        x_end: current_x + close_btn_width,
        hit: ExpandedHit::Close,
    });
    current_x += close_btn_width + group_gap;

    c.set_font_face(&config.font_face);
    c.set_font_size(28.0);

    for (gi, btn_indices) in groups.iter().enumerate() {
        let group_width = btn_indices.len() as f64 * btn_width;

        if complete_redraw {
            let color = BUTTON_COLOR_INACTIVE;
            c.set_source_rgb(color, color, color);
            c.new_sub_path();
            let gl = current_x + 2.0;
            let gr = current_x + group_width - 2.0;
            c.arc(gr - radius, bot, radius, (-90.0f64).to_radians(), (0.0f64).to_radians());
            c.arc(gr - radius, top, radius, (0.0f64).to_radians(), (90.0f64).to_radians());
            c.arc(gl + radius, top, radius, (90.0f64).to_radians(), (180.0f64).to_radians());
            c.arc(gl + radius, bot, radius, (180.0f64).to_radians(), (270.0f64).to_radians());
            c.close_path();
            let _ = c.fill();
        }

        let group_count = btn_indices.len();
        let g_left = current_x + 2.0;
        let g_right = current_x + group_width - 2.0;

        // Collect active state before mutable borrows
        let active_flags: Vec<bool> = btn_indices.iter().map(|&idx| layer.buttons[idx].1.active).collect();

        for (bi, &idx) in btn_indices.iter().enumerate() {
            let bx = current_x + bi as f64 * btn_width;

            if active_flags[bi] && complete_redraw {
                let is_first = bi == 0;
                let is_last = bi == group_count - 1;
                c.set_source_rgb(BUTTON_COLOR_ACTIVE, BUTTON_COLOR_ACTIVE, BUTTON_COLOR_ACTIVE);

                if !is_first && !is_last {
                    c.rectangle(bx, bot, btn_width, top - bot);
                } else {
                    let hl = if is_first { g_left } else { bx };
                    let hr = if is_last { g_right } else { bx + btn_width };
                    c.new_sub_path();
                    if is_last {
                        c.arc(hr - radius, bot, radius, (-90.0f64).to_radians(), (0.0f64).to_radians());
                        c.arc(hr - radius, top, radius, (0.0f64).to_radians(), (90.0f64).to_radians());
                    } else {
                        c.move_to(hr, bot);
                        c.line_to(hr, top);
                    }
                    if is_first {
                        c.arc(hl + radius, top, radius, (90.0f64).to_radians(), (180.0f64).to_radians());
                        c.arc(hl + radius, bot, radius, (180.0f64).to_radians(), (270.0f64).to_radians());
                    } else {
                        c.line_to(hl, top);
                        c.line_to(hl, bot);
                    }
                    c.close_path();
                }
                let _ = c.fill();
            }

            let (_, button) = &mut layer.buttons[idx];
            c.set_source_rgb(1.0, 1.0, 1.0);
            button.render_with_sf(&c, height, bx, btn_width.ceil() as u64, 0.0, config.sf_symbols_face.as_ref());
            button.changed = false;

            hit_regions.push(ExpandedHitRegion {
                x_start: bx,
                x_end: bx + btn_width,
                hit: ExpandedHit::Button(idx),
            });

            if bi < group_count - 1 {
                let this_active = active_flags[bi];
                let next_active = active_flags[bi + 1];
                if !this_active && !next_active {
                    let sep_x = bx + btn_width;
                    c.set_source_rgb(0.1, 0.1, 0.1);
                    c.rectangle(sep_x - 0.5, bot + 4.0, 1.0, (top - bot) - 8.0);
                    let _ = c.fill();
                }
            }
        }

        current_x += group_width;
        if gi < groups.len() - 1 {
            current_x += group_gap;
        }
    }

    hit_regions
}

fn main() {
    let mut drm = DrmBackend::open_card().unwrap();
    let (height, width) = drm.mode().size();
    let _ = panic::catch_unwind(AssertUnwindSafe(|| real_main(&mut drm)));
    let crash_bitmap = include_bytes!("crash_bitmap.raw");
    let mut map = drm.map().unwrap();
    let data = map.as_mut();
    let mut wptr = 0;
    for byte in crash_bitmap {
        for i in 0..8 {
            let bit = ((byte >> i) & 0x1) == 0;
            let color = if bit { 0xFF } else { 0x0 };
            data[wptr] = color;
            data[wptr + 1] = color;
            data[wptr + 2] = color;
            data[wptr + 3] = color;
            wptr += 4;
        }
    }
    drop(map);
    drm.dirty(&[ClipRect::new(0, 0, height, width)]).unwrap();
    let mut sigset = SigSet::empty();
    sigset.add(Signal::SIGTERM);
    sigset.wait().unwrap();
}

fn real_main(drm: &mut DrmBackend) {
    let (height, width) = drm.mode().size();
    let (db_width, db_height) = drm.fb_info().unwrap().size();
    let mut uinput = UInputHandle::new(OpenOptions::new().write(true).open("/dev/uinput").unwrap());
    let mut backlight = BacklightManager::new();
    let mut cfg_mgr = ConfigManager::new();
    let (mut cfg, mut layers) = cfg_mgr.load_config(width);
    let mut pixel_shift = PixelShiftManager::new();

    // Connect to Hyprland IPC before dropping privileges
    let mut hyprland = HyprlandListener::connect();
    if hyprland.is_some() {
        println!("Connected to Hyprland IPC for app-specific Touch Bar");
    }

    // Connect to D-Bus session bus for MPRIS before dropping privileges
    let mut mpris = MprisWatcher::new();

    // Build control strip
    let virtual_esc = has_virtual_esc(width);
    let mut control_strip = ControlStrip::new(&cfg.control_strip_keys, width);
    let mut expanded_layer = FunctionLayer::with_config(cfg.expanded_strip_keys.clone());
    let mut expanded_hit_regions: Vec<ExpandedHitRegion> = Vec::new();

    let app_zone_offset = if virtual_esc { ESC_WIDTH_PX + ESC_GAP_PX } else { 0.0 };
    let app_zone_width = control_strip.x_offset - app_zone_offset;

    let mut animations = AnimationManager::new(cfg.enable_animations, cfg.animation_duration_ms);
    let mut esc_active = false;
    let mut mode = TouchBarMode::Normal;
    let mut active_app_class = String::new();
    let mut overlay_slider: Option<Slider> = None;
    let mut slider_dismiss_at: Option<std::time::Instant> = None;
    let mut close_active = false;
    let mut active_slider_trigger: Option<usize> = None;

    // Before dropping privileges, make PipeWire socket accessible for volume control.
    // /run/user/<uid>/ is 700 and ProtectHome=true hides it, so bind-mount the socket.
    setup_pipewire_access();

    let groups = ["input", "video"];
    PrivDrop::default()
        .user("nobody")
        .group_list(&groups)
        .apply()
        .unwrap_or_else(|e| panic!("Failed to drop privileges: {}", e));

    let mut surface =
        ImageSurface::create(Format::ARgb32, db_width as i32, db_height as i32).unwrap();
    let mut active_layer: usize = 0;
    let mut needs_complete_redraw = true;

    let mut input_tb = Libinput::new_with_udev(Interface);
    let mut input_main = Libinput::new_with_udev(Interface);
    input_tb.udev_assign_seat("seat-touchbar").unwrap();
    input_main.udev_assign_seat("seat0").unwrap();
    let udev_monitor = MonitorBuilder::new()
        .unwrap()
        .match_subsystem("power_supply")
        .unwrap()
        .listen()
        .unwrap();
    let epoll = Epoll::new(EpollCreateFlags::empty()).unwrap();
    epoll
        .add(input_main.as_fd(), EpollEvent::new(EpollFlags::EPOLLIN, 0))
        .unwrap();
    epoll
        .add(input_tb.as_fd(), EpollEvent::new(EpollFlags::EPOLLIN, 1))
        .unwrap();
    epoll
        .add(cfg_mgr.fd(), EpollEvent::new(EpollFlags::EPOLLIN, 2))
        .unwrap();
    epoll
        .add(&udev_monitor, EpollEvent::new(EpollFlags::EPOLLIN, 3))
        .unwrap();
    if let Some(ref hypr) = hyprland {
        epoll
            .add(hypr, EpollEvent::new(EpollFlags::EPOLLIN, 4))
            .unwrap();
    }

    // SIGUSR1 handler for Touch Bar screenshots
    let mut screenshot_mask = SigSet::empty();
    screenshot_mask.add(Signal::SIGUSR1);
    screenshot_mask.thread_block().unwrap();
    let signal_fd = SignalFd::with_flags(&screenshot_mask, SfdFlags::SFD_NONBLOCK).unwrap();
    epoll
        .add(&signal_fd, EpollEvent::new(EpollFlags::EPOLLIN, 5))
        .unwrap();

    uinput.set_evbit(EventKind::Key).unwrap();
    for k in Key::iter() {
        uinput.set_keybit(k).unwrap();
    }
    let mut dev_name_c = [0 as c_char; 80];
    let dev_name = "Dynamic Function Row Virtual Input Device".as_bytes();
    for i in 0..dev_name.len() {
        dev_name_c[i] = dev_name[i] as c_char;
    }
    uinput
        .dev_setup(&uinput_setup {
            id: input_id {
                bustype: 0x19,
                vendor: 0x1209,
                product: 0x316E,
                version: 1,
            },
            ff_effects_max: 0,
            name: dev_name_c,
        })
        .unwrap();
    uinput.dev_create().unwrap();

    let mut digitizer: Option<InputDevice> = None;
    let mut touches: HashMap<u32, TouchTarget> = HashMap::new();
    let mut last_redraw_ts = if layers[active_layer].faster_refresh {
        Local::now().second()
    } else {
        Local::now().minute()
    };
    let mut mpris_poll_counter: u32 = 0;

    loop {
        if cfg_mgr.update_config(&mut cfg, &mut layers, width) {
            active_layer = 0;
            control_strip = ControlStrip::new(&cfg.control_strip_keys, width);
            expanded_layer = FunctionLayer::with_config(cfg.expanded_strip_keys.clone());
            expanded_hit_regions.clear();
            animations = AnimationManager::new(cfg.enable_animations, cfg.animation_duration_ms);
            mode = TouchBarMode::Normal;
            overlay_slider = None;
            slider_dismiss_at = None;
            active_slider_trigger = None;
            needs_complete_redraw = true;
        }

        // Poll Hyprland for active window changes
        if let Some(ref mut hypr) = hyprland {
            if hypr.poll() {
                let new_class = hypr.active_class.clone();
                if new_class != active_app_class {
                    active_app_class = new_class;
                    needs_complete_redraw = true;
                    animations.start(AnimationKind::LayerTransition);
                }
            }
        }

        // Poll MPRIS periodically (every ~5 loop iterations to avoid overhead)
        mpris_poll_counter += 1;
        if mpris_poll_counter >= 5 {
            mpris_poll_counter = 0;
            if mpris.poll() {
                needs_complete_redraw = true;
            }
        }

        let now = Local::now();
        let ms_left = ((60 - now.second()) * 1000) as i32;
        let mut next_timeout_ms = min(ms_left, TIMEOUT_MS);

        if cfg.enable_pixel_shift {
            let (pixel_shift_needs_redraw, pixel_shift_next_timeout_ms) = pixel_shift.update();
            if pixel_shift_needs_redraw {
                needs_complete_redraw = true;
            }
            next_timeout_ms = min(next_timeout_ms, pixel_shift_next_timeout_ms);
        }

        if let Some(anim_timeout) = animations.next_frame_timeout_ms() {
            next_timeout_ms = min(next_timeout_ms, anim_timeout);
            if animations.update() {
                needs_complete_redraw = true;
            }
        }

        if mode == TouchBarMode::SliderOverlay && !touches.is_empty() {
            next_timeout_ms = min(next_timeout_ms, 16);
        }

        let current_ts = if layers[active_layer].faster_refresh {
            Local::now().second()
        } else {
            Local::now().minute()
        };
        if layers[active_layer].displays_time && (current_ts != last_redraw_ts) {
            needs_complete_redraw = true;
            last_redraw_ts = current_ts;
        }
        if layers[active_layer].displays_battery {
            for button in &mut layers[active_layer].buttons {
                if let ButtonImage::Battery(_, _, _) = button.1.image {
                    button.1.changed = true;
                }
            }
        }

        control_strip.refresh_dynamic_icons();

        // Refresh dynamic icons in expanded layer (mute + play/pause)
        if mode == TouchBarMode::ExpandedStrip {
            let muted = crate::slider::is_muted();
            let playing = mpris.current.as_ref().map_or(false, |np| np.playing);
            for (_, button) in expanded_layer.buttons.iter_mut() {
                if button.action.contains(&Key::Mute) {
                    let icon_name = if muted { "volume_off" } else { "volume_up" };
                    if let Some(ch) = config::sf_symbol_char(icon_name) {
                        let needs = match &button.image {
                            ButtonImage::SfSymbol(c) => *c != ch,
                            _ => true,
                        };
                        if needs {
                            button.image = ButtonImage::SfSymbol(ch);
                            button.changed = true;
                        }
                    }
                }
                if button.action.contains(&Key::PlayPause) {
                    let icon_name = if playing { "pause" } else { "play" };
                    if let Some(ch) = config::sf_symbol_char(icon_name) {
                        let needs = match &button.image {
                            ButtonImage::SfSymbol(c) => *c != ch,
                            _ => true,
                        };
                        if needs {
                            button.image = ButtonImage::SfSymbol(ch);
                            button.changed = true;
                        }
                    }
                }
            }
        }

        if let Some(ref mut sl) = overlay_slider {
            sl.refresh();
        }

        // Auto-dismiss slider overlay after timeout
        if mode == TouchBarMode::SliderOverlay && touches.is_empty() {
            if let Some(dismiss_at) = slider_dismiss_at {
                if std::time::Instant::now() >= dismiss_at {
                    mode = TouchBarMode::Normal;
                    overlay_slider = None;
                    slider_dismiss_at = None;
                    active_slider_trigger = None;
                    needs_complete_redraw = true;
                } else {
                    let remaining = dismiss_at.duration_since(std::time::Instant::now());
                    next_timeout_ms = min(next_timeout_ms, remaining.as_millis() as i32 + 1);
                }
            }
        }

        // When Fn is held (active_layer==1), override to full-bar F-key mode
        let fn_held = active_layer == 1;

        if needs_complete_redraw || layers[active_layer].buttons.iter().any(|b| b.1.changed)
            || control_strip.buttons.iter().any(|b| b.changed)
        {
            let shift = if cfg.enable_pixel_shift {
                pixel_shift.get()
            } else {
                (0.0, 0.0)
            };

            if fn_held {
                // Fn pressed: full-bar layout with Esc + F-keys spanning entire width
                if virtual_esc {
                    let _ = draw_esc_key(&cfg, &surface, height as i32, esc_active);
                }
                let fn_zone_width = width as f64 - app_zone_offset;
                layers[active_layer].draw(
                    &cfg, width as i32, height as i32, &surface, shift,
                    needs_complete_redraw, fn_zone_width, app_zone_offset, None,
                );
            } else {
                match mode {
                    TouchBarMode::Normal => {
                        if virtual_esc {
                            let _ = draw_esc_key(&cfg, &surface, height as i32, esc_active);
                        }

                        // Default: blank black center
                        if let Ok(c) = Context::new(&surface) {
                            c.translate(height as f64, 0.0);
                            c.rotate((90.0f64).to_radians());
                            c.set_source_rgb(0.0, 0.0, 0.0);
                            c.rectangle(app_zone_offset, 0.0, app_zone_width, height as f64);
                            let _ = c.fill();
                        }

                        control_strip.draw(&cfg, height as i32, &surface, needs_complete_redraw);
                    }
                    TouchBarMode::SliderOverlay => {
                        // Esc + close (x) button on the left
                        if virtual_esc {
                            let _ = draw_esc_key(&cfg, &surface, height as i32, esc_active);
                        }
                        let close_x = ESC_WIDTH_PX + ESC_GAP_PX;
                        draw_close_button(&cfg, &surface, height as i32, close_x, close_active);
                        let content_offset = close_x + CLOSE_BUTTON_WIDTH + CLOSE_GAP_PX;
                        let content_width = control_strip.x_offset - content_offset;

                        if let Some(ref sl) = overlay_slider {
                            if let Ok(c) = Context::new(&surface) {
                                c.translate(height as f64, 0.0);
                                c.rotate((90.0f64).to_radians());
                                sl.draw_overlay(&c, content_offset, content_width, height as i32, cfg.sf_symbols_face.as_ref());
                            }
                        }

                        control_strip.draw(&cfg, height as i32, &surface, needs_complete_redraw);
                    }
                    TouchBarMode::ExpandedStrip => {
                        if virtual_esc {
                            let _ = draw_esc_key(&cfg, &surface, height as i32, esc_active);
                        }
                        let exp_offset = if virtual_esc { ESC_WIDTH_PX + ESC_GAP_PX } else { 0.0 };

                        expanded_hit_regions = draw_grouped_expanded(
                            &cfg, &mut expanded_layer, &surface,
                            width as i32, height as i32,
                            exp_offset, close_active, needs_complete_redraw,
                        );
                    }
                }
            }

            if let Ok(data) = surface.data() {
                if let Ok(mut map) = drm.map() {
                    map.as_mut()[..data.len()].copy_from_slice(&data);
                } else {
                    eprintln!("Warning: DRM map failed (memory pressure), skipping frame");
                }
                drop(data);
                let _ = drm.dirty(&[ClipRect::new(0, 0, height, width)]);
            } else {
                eprintln!("Warning: surface data failed (memory pressure), skipping frame");
            }
            needs_complete_redraw = false;
        }

        // Check for SIGUSR1 screenshot request
        // Uses /run/ because systemd PrivateTmp=true hides /tmp
        if let Ok(Some(_sig)) = signal_fd.read_signal() {
            let screenshot_path = "/dev/shm/touchbar-screenshot.png";
            match File::create(screenshot_path) {
                Ok(mut png_file) => {
                    surface.write_to_png(&mut png_file).unwrap();
                    println!("Screenshot saved to {screenshot_path}");
                }
                Err(e) => println!("Screenshot failed: {e}"),
            }
        }

        match epoll.wait(
            &mut [EpollEvent::new(EpollFlags::EPOLLIN, 0)],
            next_timeout_ms as u16,
        ) {
            Err(Errno::EINTR) | Ok(_) => 0,
            e => e.unwrap(),
        };

        _ = udev_monitor.iter().last();

        input_tb.dispatch().unwrap();
        input_main.dispatch().unwrap();
        for event in &mut input_tb.clone().chain(input_main.clone()) {
            backlight.process_event(&event);
            match event {
                Event::Device(DeviceEvent::Added(evt)) => {
                    let dev = evt.device();
                    if dev.name().contains(" Touch Bar") {
                        digitizer = Some(dev);
                    }
                }
                Event::Keyboard(KeyboardEvent::Key(key)) => {
                    if key.key() == Key::Fn as u32 {
                        let new_layer = match key.key_state() {
                            KeyState::Pressed => 1,
                            KeyState::Released => 0,
                        };
                        if active_layer != new_layer {
                            active_layer = new_layer;
                            needs_complete_redraw = true;
                            animations.start(AnimationKind::LayerTransition);
                            if new_layer == 1 {
                                mode = TouchBarMode::Normal;
                                overlay_slider = None;
                                slider_dismiss_at = None;
                                active_slider_trigger = None;
                                control_strip.mark_all_changed();
                            }
                        }
                    }
                }
                Event::Touch(te) => {
                    if Some(te.device()) != digitizer || backlight.current_bl() == 0 {
                        continue;
                    }
                    match te {
                        TouchEvent::Down(dn) => {
                            let x = dn.x_transformed(width as u32);
                            let y = dn.y_transformed(height as u32);

                            // Check Esc key (always present on left)
                            if virtual_esc && x < ESC_WIDTH_PX
                                && y > 0.1 * height as f64 && y < 0.9 * height as f64
                            {
                                touches.insert(dn.seat_slot(), TouchTarget::Esc);
                                esc_active = true;
                                toggle_keys(&mut uinput, &vec![Key::Esc], 1);
                                needs_complete_redraw = true;
                                continue;
                            }

                            // Check close (x) button (in slider mode, next to esc)
                            if !fn_held && mode == TouchBarMode::SliderOverlay {
                                let close_x = ESC_WIDTH_PX + ESC_GAP_PX;
                                let close_end = close_x + CLOSE_BUTTON_WIDTH;
                                if x >= close_x && x < close_end
                                    && y > 0.1 * height as f64 && y < 0.9 * height as f64
                                {
                                    close_active = true;
                                    needs_complete_redraw = true;
                                    touches.insert(dn.seat_slot(), TouchTarget::Close);
                                    continue;
                                }
                            }

                            match mode {
                                TouchBarMode::Normal | TouchBarMode::SliderOverlay => {
                                    // Check control strip hit
                                    if let Some(hit) = control_strip.hit(height, x, y) {
                                        match hit {
                                            StripHit::Chevron => {
                                                mode = TouchBarMode::ExpandedStrip;
                                                overlay_slider = None;
                                                active_slider_trigger = None;
                                                needs_complete_redraw = true;
                                                animations.start(AnimationKind::StripExpand);
                                                touches.insert(dn.seat_slot(), TouchTarget::Strip(hit));
                                            }
                                            StripHit::Button(idx) => {
                                                control_strip.set_button_active(idx, true, &mut uinput);
                                                touches.insert(dn.seat_slot(), TouchTarget::Strip(hit));
                                                needs_complete_redraw = true;
                                            }
                                            StripHit::SliderTrigger(idx) => {
                                                if mode == TouchBarMode::SliderOverlay && active_slider_trigger == Some(idx) {
                                                    mode = TouchBarMode::Normal;
                                                    overlay_slider = None;
                                                    slider_dismiss_at = None;
                                                    active_slider_trigger = None;
                                                    control_strip.mark_all_changed();
                                                } else if let Some(kind) = control_strip.get_slider_kind(idx) {
                                                    overlay_slider = Some(Slider::new(kind));
                                                    mode = TouchBarMode::SliderOverlay;
                                                    slider_dismiss_at = Some(std::time::Instant::now() + std::time::Duration::from_secs(4));
                                                    active_slider_trigger = Some(idx);
                                                }
                                                needs_complete_redraw = true;
                                                touches.insert(dn.seat_slot(), TouchTarget::Strip(hit));
                                            }
                                        }
                                        continue;
                                    }

                                    // Check slider overlay drag
                                    if mode == TouchBarMode::SliderOverlay {
                                        let slider_offset = ESC_WIDTH_PX + ESC_GAP_PX + CLOSE_BUTTON_WIDTH + CLOSE_GAP_PX;
                                        let slider_width = control_strip.x_offset - slider_offset;
                                        if x >= slider_offset && x <= slider_offset + slider_width {
                                            if let Some(ref mut sl) = overlay_slider {
                                                let frac = Slider::overlay_fraction(x, slider_offset, slider_width);
                                                sl.set_value(frac);
                                                slider_dismiss_at = Some(std::time::Instant::now() + std::time::Duration::from_secs(4));
                                                needs_complete_redraw = true;
                                                touches.insert(dn.seat_slot(), TouchTarget::SliderDrag);
                                            }
                                            continue;
                                        }
                                    }

                                    // Check app zone hit (only when Fn layer active)
                                    if active_layer == 1 {
                                        if let Some(btn) = layers[active_layer].hit(
                                            app_zone_width, app_zone_offset, height, x, y, None,
                                        ) {
                                            touches.insert(dn.seat_slot(), TouchTarget::AppZone(active_layer, btn));
                                            layers[active_layer].buttons[btn].1.set_active(&mut uinput, true);
                                        }
                                    }
                                }
                                TouchBarMode::ExpandedStrip => {
                                    if y > 0.1 * height as f64 && y < 0.9 * height as f64 {
                                        let mut hit_found = false;
                                        for region in &expanded_hit_regions {
                                            if x >= region.x_start && x < region.x_end {
                                                match region.hit {
                                                    ExpandedHit::Close => {
                                                        close_active = true;
                                                        needs_complete_redraw = true;
                                                        touches.insert(dn.seat_slot(), TouchTarget::Close);
                                                    }
                                                    ExpandedHit::Button(idx) => {
                                                        touches.insert(dn.seat_slot(), TouchTarget::ExpandedStrip(idx));
                                                        expanded_layer.buttons[idx].1.set_active(&mut uinput, true);
                                                    }
                                                }
                                                hit_found = true;
                                                break;
                                            }
                                        }
                                        if hit_found {
                                            needs_complete_redraw = true;
                                        }
                                    }
                                }
                            }
                        }
                        TouchEvent::Motion(mtn) => {
                            if !touches.contains_key(&mtn.seat_slot()) {
                                continue;
                            }
                            let x = mtn.x_transformed(width as u32);
                            let y = mtn.y_transformed(height as u32);

                            match touches.get(&mtn.seat_slot()).copied() {
                                Some(TouchTarget::SliderDrag) => {
                                    if let Some(ref mut sl) = overlay_slider {
                                        let slider_offset = ESC_WIDTH_PX + ESC_GAP_PX + CLOSE_BUTTON_WIDTH + CLOSE_GAP_PX;
                                        let slider_width = control_strip.x_offset - slider_offset;
                                        let frac = Slider::overlay_fraction(x, slider_offset, slider_width);
                                        sl.set_value(frac);
                                        slider_dismiss_at = Some(std::time::Instant::now() + std::time::Duration::from_secs(4));
                                        needs_complete_redraw = true;
                                    }
                                }
                                Some(TouchTarget::AppZone(layer, btn)) => {
                                    let hit = layers[layer]
                                        .hit(app_zone_width, app_zone_offset, height, x, y, Some(btn))
                                        .is_some();
                                    layers[layer].buttons[btn].1.set_active(&mut uinput, hit);
                                }
                                Some(TouchTarget::ExpandedStrip(btn)) => {
                                    let hit = expanded_hit_regions.iter().any(|r| {
                                        matches!(r.hit, ExpandedHit::Button(idx) if idx == btn)
                                            && x >= r.x_start && x < r.x_end
                                            && y > 0.1 * height as f64 && y < 0.9 * height as f64
                                    });
                                    expanded_layer.buttons[btn].1.set_active(&mut uinput, hit);
                                }
                                _ => {}
                            }
                        }
                        TouchEvent::Up(up) => {
                            if !touches.contains_key(&up.seat_slot()) {
                                continue;
                            }
                            match touches.remove(&up.seat_slot()) {
                                Some(TouchTarget::Esc) => {
                                    esc_active = false;
                                    toggle_keys(&mut uinput, &vec![Key::Esc], 0);
                                    needs_complete_redraw = true;
                                }
                                Some(TouchTarget::Close) => {
                                    close_active = false;
                                    mode = TouchBarMode::Normal;
                                    overlay_slider = None;
                                    slider_dismiss_at = None;
                                    active_slider_trigger = None;
                                    control_strip.mark_all_changed();
                                    needs_complete_redraw = true;
                                }
                                Some(TouchTarget::AppZone(layer, btn)) => {
                                    layers[layer].buttons[btn].1.set_active(&mut uinput, false);
                                }
                                Some(TouchTarget::Strip(StripHit::Button(idx))) => {
                                    control_strip.set_button_active(idx, false, &mut uinput);
                                    std::thread::sleep(std::time::Duration::from_millis(50));
                                    crate::slider::force_audio_refresh();
                                    control_strip.refresh_dynamic_icons();
                                    needs_complete_redraw = true;
                                }
                                Some(TouchTarget::ExpandedStrip(btn)) => {
                                    expanded_layer.buttons[btn].1.set_active(&mut uinput, false);
                                    if expanded_layer.buttons[btn].1.action.contains(&Key::Mute)
                                        || expanded_layer.buttons[btn].1.action.contains(&Key::VolumeUp)
                                        || expanded_layer.buttons[btn].1.action.contains(&Key::VolumeDown)
                                    {
                                        std::thread::sleep(std::time::Duration::from_millis(50));
                                        crate::slider::force_audio_refresh();
                                    }
                                    needs_complete_redraw = true;
                                }
                                Some(TouchTarget::SliderDrag) => {
                                    if let Some(ref mut sl) = overlay_slider {
                                        sl.end_drag();
                                    }
                                    crate::slider::force_audio_refresh();
                                    control_strip.refresh_dynamic_icons();
                                    needs_complete_redraw = true;
                                }
                                _ => {}
                            }
                        }
                        _ => {}
                    }
                }
                _ => {}
            }
        }
        backlight.update_backlight(&cfg);
    }
}
