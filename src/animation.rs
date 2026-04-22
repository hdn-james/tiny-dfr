use std::time::Instant;

const FRAME_INTERVAL_MS: u32 = 33; // ~30fps

#[allow(dead_code)]
pub struct AnimationManager {
    active: Option<ActiveAnimation>,
    pub enable: bool,
    pub duration_ms: u32,
}

struct ActiveAnimation {
    kind: AnimationKind,
    start: Instant,
    duration_ms: u32,
}

#[derive(Clone, Copy, Debug)]
#[allow(dead_code)]
pub enum AnimationKind {
    LayerTransition,
    ButtonPress(usize),
    StripExpand,
    StripCollapse,
}

#[allow(dead_code)]
impl AnimationManager {
    pub fn new(enable: bool, duration_ms: u32) -> AnimationManager {
        AnimationManager {
            active: None,
            enable,
            duration_ms,
        }
    }

    pub fn start(&mut self, kind: AnimationKind) {
        if !self.enable {
            return;
        }
        let duration = match kind {
            AnimationKind::ButtonPress(_) => self.duration_ms / 2,
            _ => self.duration_ms,
        };
        self.active = Some(ActiveAnimation {
            kind,
            start: Instant::now(),
            duration_ms: duration,
        });
    }

    pub fn is_animating(&self) -> bool {
        self.active.is_some()
    }

    pub fn progress(&self) -> f64 {
        match &self.active {
            Some(anim) => {
                let elapsed = anim.start.elapsed().as_millis() as f64;
                let t = (elapsed / anim.duration_ms as f64).min(1.0);
                ease_out_cubic(t)
            }
            None => 1.0,
        }
    }

    pub fn kind(&self) -> Option<AnimationKind> {
        self.active.as_ref().map(|a| a.kind)
    }

    pub fn update(&mut self) -> bool {
        if let Some(ref anim) = self.active {
            let elapsed = anim.start.elapsed().as_millis() as u32;
            if elapsed >= anim.duration_ms {
                self.active = None;
                return true;
            }
            return true;
        }
        false
    }

    pub fn next_frame_timeout_ms(&self) -> Option<i32> {
        if self.active.is_some() {
            Some(FRAME_INTERVAL_MS as i32)
        } else {
            None
        }
    }

    pub fn opacity(&self) -> f64 {
        match &self.active {
            Some(anim) => {
                let elapsed = anim.start.elapsed().as_millis() as f64;
                let t = (elapsed / anim.duration_ms as f64).min(1.0);
                match anim.kind {
                    AnimationKind::LayerTransition => ease_out_cubic(t),
                    AnimationKind::StripExpand => ease_out_cubic(t),
                    AnimationKind::StripCollapse => ease_out_cubic(t),
                    AnimationKind::ButtonPress(_) => {
                        if t < 0.5 { 1.0 - t * 0.4 } else { 0.8 + (t - 0.5) * 0.4 }
                    }
                }
            }
            None => 1.0,
        }
    }
}

#[allow(dead_code)]
fn ease_out_cubic(t: f64) -> f64 {
    1.0 - (1.0 - t).powi(3)
}
