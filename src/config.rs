use crate::fonts::{FontConfig, Pattern};
use crate::FunctionLayer;
use anyhow::Error;
use cairo::FontFace;
use freetype::Library as FtLibrary;
use input_linux::Key;
use nix::{
    errno::Errno,
    sys::inotify::{AddWatchFlags, InitFlags, Inotify, InotifyEvent, WatchDescriptor},
};
use serde::{
    de::{self, Visitor},
    Deserialize, Deserializer,
};
use std::{collections::HashMap, fmt, fs::read_to_string, os::fd::AsFd};

const USER_CFG_PATH: &str = "/etc/tiny-dfr/config.toml";

pub struct Config {
    pub show_button_outlines: bool,
    pub enable_pixel_shift: bool,
    pub font_face: FontFace,
    pub sf_symbols_face: Option<FontFace>,
    pub adaptive_brightness: bool,
    pub active_brightness: u32,
    pub control_strip_keys: Vec<ButtonConfig>,
    pub expanded_strip_keys: Vec<ButtonConfig>,
    #[allow(dead_code)]
    pub app_configs: HashMap<String, Vec<ButtonConfig>>,
    pub enable_animations: bool,
    pub animation_duration_ms: u32,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct ConfigProxy {
    media_layer_default: Option<bool>,
    show_button_outlines: Option<bool>,
    enable_pixel_shift: Option<bool>,
    font_template: Option<String>,
    adaptive_brightness: Option<bool>,
    active_brightness: Option<u32>,
    primary_layer_keys: Option<Vec<ButtonConfig>>,
    media_layer_keys: Option<Vec<ButtonConfig>>,
    control_strip: Option<ControlStripProxy>,
    apps: Option<HashMap<String, AppProxy>>,
    animations: Option<AnimationsProxy>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct ControlStripProxy {
    keys: Option<Vec<ButtonConfig>>,
    expanded_keys: Option<Vec<ButtonConfig>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct AppProxy {
    keys: Vec<ButtonConfig>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct AnimationsProxy {
    enable: Option<bool>,
    duration_ms: Option<u32>,
}

fn array_or_single<'de, D>(deserializer: D) -> Result<Vec<Key>, D::Error>
where
    D: Deserializer<'de>,
{
    struct ArrayOrSingle;

    impl<'de> Visitor<'de> for ArrayOrSingle {
        type Value = Vec<Key>;

        fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
            f.write_str("string or array of strings")
        }

        fn visit_str<E: de::Error>(self, value: &str) -> Result<Vec<Key>, E> {
            Ok(vec![Deserialize::deserialize(
                de::value::BorrowedStrDeserializer::new(value),
            )?])
        }

        fn visit_seq<A: de::SeqAccess<'de>>(self, seq: A) -> Result<Vec<Key>, A::Error> {
            Deserialize::deserialize(de::value::SeqAccessDeserializer::new(seq))
        }
    }

    deserializer.deserialize_any(ArrayOrSingle)
}

#[derive(Deserialize, Clone)]
#[serde(rename_all = "PascalCase")]
pub struct ButtonConfig {
    #[serde(alias = "Svg")]
    pub icon: Option<String>,
    pub text: Option<String>,
    pub theme: Option<String>,
    pub time: Option<String>,
    pub battery: Option<String>,
    pub locale: Option<String>,
    pub slider: Option<String>,
    #[serde(deserialize_with = "array_or_single", default)]
    pub action: Vec<Key>,
    pub stretch: Option<usize>,
    pub group: Option<usize>,
}

fn load_font(name: &str) -> FontFace {
    let fontconfig = FontConfig::new();
    let mut pattern = Pattern::new(name);
    fontconfig.perform_substitutions(&mut pattern);
    let pat_match = match fontconfig.match_pattern(&pattern) {
        Ok(pat) => pat,
        Err(_) => panic!("Unable to find specified font. If you are using the default config, make sure you have at least one font installed")
    };
    let file_name = pat_match.get_file_name();
    let file_idx = pat_match.get_font_index();
    let ft_library = FtLibrary::init().unwrap();
    let face = ft_library.new_face(file_name, file_idx).unwrap();
    FontFace::create_from_ft(&face).unwrap()
}

const SF_SYMBOLS_FONT_PATH: &str = "/usr/share/tiny-dfr/SFSymbolsFallback.otf";

fn load_sf_symbols() -> Option<FontFace> {
    let path = std::path::Path::new(SF_SYMBOLS_FONT_PATH);
    if !path.exists() {
        println!("SF Symbols font not found at {SF_SYMBOLS_FONT_PATH}, using SVG icons");
        return None;
    }
    let ft_library = FtLibrary::init().ok()?;
    let face = ft_library.new_face(SF_SYMBOLS_FONT_PATH, 0).ok()?;
    let font_face = FontFace::create_from_ft(&face).ok()?;
    println!("Loaded SF Symbols font from {SF_SYMBOLS_FONT_PATH}");
    Some(font_face)
}

pub fn sf_symbol_char(icon_name: &str) -> Option<char> {
    let cp: u32 = match icon_name {
        "brightness_high"  => 0x1001AE, // sun.max.fill
        "brightness_low"   => 0x1001AC, // sun.min.fill
        "volume_up"        => 0x1002A9, // speaker.wave.3.fill
        "volume_off"       => 0x1002A3, // speaker.slash.fill
        "volume_down"      => 0x1002A5, // speaker.wave.1.fill
        "volume_none"      => 0x1002A1, // speaker.fill (no waves)
        "volume_medium"    => 0x1002A7, // speaker.wave.2.fill
        "mic_off"          => 0x1002B3, // mic.slash.fill
        "mic_on"           => 0x1002B1, // mic.fill
        "escape"           => 0x1001A7, // escape
        "search"           => 0x1002AB, // magnifyingglass
        "play_pause"       => 0x100288, // playpause.fill
        "play"             => 0x100284, // play.fill
        "pause"            => 0x100285, // pause.fill
        "fast_rewind"      => 0x10028A, // backward.fill
        "fast_forward"     => 0x10028C, // forward.fill
        "backlight_low"    => 0x1001ED, // light.min
        "backlight_high"   => 0x1001EE, // light.max
        "chevron_left"     => 0x100192, // chevron.compact.left
        "xmark"            => 0x100061, // xmark.circle.fill
        _ => return None,
    };
    char::from_u32(cp)
}

fn default_control_strip_keys() -> Vec<ButtonConfig> {
    vec![
        ButtonConfig {
            icon: Some("brightness_high".into()),
            text: None, theme: None, time: None, battery: None,
            locale: None, slider: Some("brightness".into()),
            action: vec![Key::BrightnessUp],
            stretch: None, group: None,
        },
        ButtonConfig {
            icon: Some("volume_up".into()),
            text: None, theme: None, time: None, battery: None,
            locale: None, slider: Some("volume".into()),
            action: vec![Key::VolumeUp],
            stretch: None, group: None,
        },
        ButtonConfig {
            icon: Some("volume_off".into()),
            text: None, theme: None, time: None, battery: None,
            locale: None, slider: None,
            action: vec![Key::Mute],
            stretch: None, group: None,
        },
    ]
}

fn default_expanded_strip_keys() -> Vec<ButtonConfig> {
    vec![
        // Group 0: Brightness
        ButtonConfig {
            icon: Some("brightness_low".into()),
            text: None, theme: None, time: None, battery: None,
            locale: None, slider: None,
            action: vec![Key::BrightnessDown],
            stretch: None, group: Some(0),
        },
        ButtonConfig {
            icon: Some("brightness_high".into()),
            text: None, theme: None, time: None, battery: None,
            locale: None, slider: None,
            action: vec![Key::BrightnessUp],
            stretch: None, group: Some(0),
        },
        // Group 1: Keyboard backlight
        ButtonConfig {
            icon: Some("backlight_low".into()),
            text: None, theme: None, time: None, battery: None,
            locale: None, slider: None,
            action: vec![Key::IllumDown],
            stretch: None, group: Some(1),
        },
        ButtonConfig {
            icon: Some("backlight_high".into()),
            text: None, theme: None, time: None, battery: None,
            locale: None, slider: None,
            action: vec![Key::IllumUp],
            stretch: None, group: Some(1),
        },
        // Group 2: Specific
        ButtonConfig {
            icon: Some("mic_off".into()),
            text: None, theme: None, time: None, battery: None,
            locale: None, slider: None,
            action: vec![Key::MicMute],
            stretch: None, group: Some(2),
        },
        ButtonConfig {
            icon: Some("search".into()),
            text: None, theme: None, time: None, battery: None,
            locale: None, slider: None,
            action: vec![Key::Search],
            stretch: None, group: Some(2),
        },
        // Group 3: Media
        ButtonConfig {
            icon: Some("fast_rewind".into()),
            text: None, theme: None, time: None, battery: None,
            locale: None, slider: None,
            action: vec![Key::PreviousSong],
            stretch: None, group: Some(3),
        },
        ButtonConfig {
            icon: Some("play_pause".into()),
            text: None, theme: None, time: None, battery: None,
            locale: None, slider: None,
            action: vec![Key::PlayPause],
            stretch: None, group: Some(3),
        },
        ButtonConfig {
            icon: Some("fast_forward".into()),
            text: None, theme: None, time: None, battery: None,
            locale: None, slider: None,
            action: vec![Key::NextSong],
            stretch: None, group: Some(3),
        },
        // Group 4: Volume
        ButtonConfig {
            icon: Some("volume_down".into()),
            text: None, theme: None, time: None, battery: None,
            locale: None, slider: None,
            action: vec![Key::VolumeDown],
            stretch: None, group: Some(4),
        },
        ButtonConfig {
            icon: Some("volume_up".into()),
            text: None, theme: None, time: None, battery: None,
            locale: None, slider: None,
            action: vec![Key::VolumeUp],
            stretch: None, group: Some(4),
        },
        ButtonConfig {
            icon: Some("volume_off".into()),
            text: None, theme: None, time: None, battery: None,
            locale: None, slider: None,
            action: vec![Key::Mute],
            stretch: None, group: Some(4),
        },
    ]
}

pub fn load_config(width: u16) -> (Config, [FunctionLayer; 2]) {
    let mut base =
        toml::from_str::<ConfigProxy>(&read_to_string("/usr/share/tiny-dfr/config.toml").unwrap())
            .unwrap();
    let user = read_to_string(USER_CFG_PATH)
        .map_err::<Error, _>(|e| e.into())
        .and_then(|r| Ok(toml::from_str::<ConfigProxy>(&r)?));
    if let Ok(user) = user {
        base.media_layer_default = user.media_layer_default.or(base.media_layer_default);
        base.show_button_outlines = user.show_button_outlines.or(base.show_button_outlines);
        base.enable_pixel_shift = user.enable_pixel_shift.or(base.enable_pixel_shift);
        base.font_template = user.font_template.or(base.font_template);
        base.adaptive_brightness = user.adaptive_brightness.or(base.adaptive_brightness);
        base.media_layer_keys = user.media_layer_keys.or(base.media_layer_keys);
        base.primary_layer_keys = user.primary_layer_keys.or(base.primary_layer_keys);
        base.active_brightness = user.active_brightness.or(base.active_brightness);
        base.control_strip = user.control_strip.or(base.control_strip);
        base.apps = user.apps.or(base.apps);
        base.animations = user.animations.or(base.animations);
    };
    let mut media_layer_keys = base.media_layer_keys.unwrap();
    let mut primary_layer_keys = base.primary_layer_keys.unwrap();

    let has_control_strip = base.control_strip.is_some();

    // On wide screens (>= 2170), Esc is always rendered separately by draw_esc_key,
    // so only insert it into function layers on narrow screens without a control strip.
    if width < 2170 && !has_control_strip {
        for layer in [&mut media_layer_keys, &mut primary_layer_keys] {
            layer.insert(
                0,
                ButtonConfig {
                    icon: None,
                    text: Some("esc".into()),
                    theme: None,
                    action: vec![Key::Esc],
                    stretch: None,
                    time: None,
                    locale: None,
                    battery: None,
                    slider: None,
                    group: None,
                },
            );
        }
    }
    let media_layer = FunctionLayer::with_config(media_layer_keys);
    let fkey_layer = FunctionLayer::with_config(primary_layer_keys);
    let layers = if base.media_layer_default.unwrap() {
        [media_layer, fkey_layer]
    } else {
        [fkey_layer, media_layer]
    };

    let control_strip_keys = base
        .control_strip
        .as_ref()
        .and_then(|cs| cs.keys.clone())
        .unwrap_or_else(default_control_strip_keys);

    let expanded_strip_keys = base
        .control_strip
        .as_ref()
        .and_then(|cs| cs.expanded_keys.clone())
        .unwrap_or_else(default_expanded_strip_keys);

    let app_configs: HashMap<String, Vec<ButtonConfig>> = base
        .apps
        .map(|apps| {
            apps.into_iter()
                .map(|(name, proxy)| (name, proxy.keys))
                .collect()
        })
        .unwrap_or_default();

    let animations = base.animations.as_ref();

    let cfg = Config {
        show_button_outlines: base.show_button_outlines.unwrap(),
        enable_pixel_shift: base.enable_pixel_shift.unwrap(),
        adaptive_brightness: base.adaptive_brightness.unwrap(),
        font_face: load_font(&base.font_template.unwrap()),
        sf_symbols_face: load_sf_symbols(),
        active_brightness: base.active_brightness.unwrap(),
        control_strip_keys,
        expanded_strip_keys,
        app_configs,
        enable_animations: animations.and_then(|a| a.enable).unwrap_or(true),
        animation_duration_ms: animations.and_then(|a| a.duration_ms).unwrap_or(150),
    };
    (cfg, layers)
}

pub struct ConfigManager {
    inotify_fd: Inotify,
    watch_desc: Option<WatchDescriptor>,
}

fn arm_inotify(inotify_fd: &Inotify) -> Option<WatchDescriptor> {
    let flags = AddWatchFlags::IN_MOVED_TO | AddWatchFlags::IN_CLOSE | AddWatchFlags::IN_ONESHOT;
    match inotify_fd.add_watch(USER_CFG_PATH, flags) {
        Ok(wd) => Some(wd),
        Err(Errno::ENOENT) => None,
        e => Some(e.unwrap()),
    }
}

impl ConfigManager {
    pub fn new() -> ConfigManager {
        let inotify_fd = Inotify::init(InitFlags::IN_NONBLOCK).unwrap();
        let watch_desc = arm_inotify(&inotify_fd);
        ConfigManager {
            inotify_fd,
            watch_desc,
        }
    }
    pub fn load_config(&self, width: u16) -> (Config, [FunctionLayer; 2]) {
        load_config(width)
    }
    pub fn update_config(
        &mut self,
        cfg: &mut Config,
        layers: &mut [FunctionLayer; 2],
        width: u16,
    ) -> bool {
        if self.watch_desc.is_none() {
            self.watch_desc = arm_inotify(&self.inotify_fd);
            return false;
        }
        match self.inotify_fd.read_events() {
            Err(Errno::EAGAIN) => false,
            r => self.handle_events(cfg, layers, width, r),
        }
    }
    #[cold]
    fn handle_events(&mut self, cfg: &mut Config, layers: &mut [FunctionLayer; 2], width: u16, evts: Result<Vec<InotifyEvent>, Errno>) -> bool {
        let mut ret = false;
        for evt in evts.unwrap() {
            if Some(evt.wd) != self.watch_desc {
                continue;
            }
            let parts = load_config(width);
            *cfg = parts.0;
            *layers = parts.1;
            ret = true;
            self.watch_desc = arm_inotify(&self.inotify_fd);
        }
        ret
    }
    pub fn fd(&self) -> &impl AsFd {
        &self.inotify_fd
    }
}
