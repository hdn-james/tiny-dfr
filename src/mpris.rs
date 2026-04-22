use std::process::Command;

pub struct NowPlaying {
    pub title: String,
    pub artist: String,
    pub playing: bool,
}

pub struct MprisWatcher {
    pub current: Option<NowPlaying>,
}

#[allow(dead_code)]
impl MprisWatcher {
    pub fn new() -> MprisWatcher {
        MprisWatcher { current: None }
    }

    pub fn poll(&mut self) -> bool {
        let new = query_playerctl();
        let changed = match (&self.current, &new) {
            (None, None) => false,
            (Some(_), None) | (None, Some(_)) => true,
            (Some(old), Some(cur)) => {
                old.title != cur.title || old.artist != cur.artist || old.playing != cur.playing
            }
        };
        if changed {
            self.current = new;
        }
        changed
    }

    pub fn play_pause(&self) {
        let _ = Command::new("playerctl").arg("play-pause").output();
    }

    pub fn next_track(&self) {
        let _ = Command::new("playerctl").arg("next").output();
    }

    pub fn prev_track(&self) {
        let _ = Command::new("playerctl").arg("previous").output();
    }
}

fn query_playerctl() -> Option<NowPlaying> {
    let status_out = Command::new("playerctl")
        .args(["status"])
        .output()
        .ok()?;
    let status_str = String::from_utf8_lossy(&status_out.stdout).trim().to_string();
    if status_str.is_empty() || status_str == "No players found" {
        return None;
    }
    let playing = status_str == "Playing";

    let meta_out = Command::new("playerctl")
        .args(["metadata", "--format", "{{title}}\n{{artist}}"])
        .output()
        .ok()?;
    let meta_str = String::from_utf8_lossy(&meta_out.stdout);
    let mut lines = meta_str.lines();
    let title = lines.next().unwrap_or("").to_string();
    let artist = lines.next().unwrap_or("").to_string();

    if title.is_empty() && !playing {
        return None;
    }

    Some(NowPlaying {
        title,
        artist,
        playing,
    })
}
