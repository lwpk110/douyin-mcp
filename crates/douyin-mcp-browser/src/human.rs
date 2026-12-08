use std::sync::Mutex;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tracing::debug;

use crate::driver::BrowserDriver;
use crate::error::BrowserResult;

/// 2D viewport coordinate used for mouse trajectory generation and pointer tracking.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct PointerPoint {
    pub x: f64,
    pub y: f64,
}

impl PointerPoint {
    pub const fn new(x: f64, y: f64) -> Self {
        Self { x, y }
    }

    pub fn distance_to(self, other: Self) -> f64 {
        let dx = self.x - other.x;
        let dy = self.y - other.y;
        (dx * dx + dy * dy).sqrt()
    }
}

/// Configuration controlling human-like pacing, typing cadence, and pointer movement.
///
/// Production runs use [`HumanPacingConfig::default`] with randomized natural ranges.
/// Offline unit/integration tests use [`HumanPacingConfig::deterministic_fast`] for
/// zero-delay execution while still exercising multi-step trajectories and character-by-character
/// typing calls.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HumanPacingConfig {
    /// Randomized delay range `(min_ms, max_ms)` between high-level actions.
    pub action_delay_ms: (u64, u64),
    /// Randomized delay range `(min_ms, max_ms)` between consecutive keystrokes.
    pub keystroke_delay_ms: (u64, u64),
    /// Extra pause range `(min_ms, max_ms)` after punctuation, `#`, or newlines.
    pub punctuation_pause_ms: (u64, u64),
    /// Probability (`0.0..=1.0`) of inserting an occasional thinking micro-pause during typing.
    pub micro_pause_probability: f64,
    /// Duration range `(min_ms, max_ms)` for an occasional typing micro-pause.
    pub micro_pause_ms: (u64, u64),
    /// Step count range `(min_steps, max_steps)` for curved mouse trajectories (minimum 2).
    pub mouse_steps: (usize, usize),
    /// Delay range `(min_ms, max_ms)` between consecutive mouse movement steps.
    pub mouse_step_delay_ms: (u64, u64),
    /// Maximum random pixel jitter (`±mouse_jitter_px`) applied along mouse trajectories.
    pub mouse_jitter_px: f64,
    /// Brief hover delay range `(min_ms, max_ms)` over target before dispatching click.
    pub hover_before_click_ms: (u64, u64),
    /// Brief settle delay range `(min_ms, max_ms)` after scrolling an element into view.
    pub post_scroll_delay_ms: (u64, u64),
}

impl Default for HumanPacingConfig {
    fn default() -> Self {
        Self {
            action_delay_ms: (240, 680),
            keystroke_delay_ms: (45, 145),
            punctuation_pause_ms: (120, 320),
            micro_pause_probability: 0.06,
            micro_pause_ms: (260, 620),
            mouse_steps: (8, 16),
            mouse_step_delay_ms: (8, 22),
            mouse_jitter_px: 3.5,
            hover_before_click_ms: (90, 260),
            post_scroll_delay_ms: (120, 300),
        }
    }
}

impl HumanPacingConfig {
    /// Zero-delay preset for fast, repeatable offline tests.
    ///
    /// Still generates multi-step mouse trajectories (`4` steps) and emits every
    /// character-by-character typing call so tests verify human-like interaction
    /// structure without sleeping.
    pub fn deterministic_fast() -> Self {
        Self {
            action_delay_ms: (0, 0),
            keystroke_delay_ms: (0, 0),
            punctuation_pause_ms: (0, 0),
            micro_pause_probability: 0.0,
            micro_pause_ms: (0, 0),
            mouse_steps: (4, 4),
            mouse_step_delay_ms: (0, 0),
            mouse_jitter_px: 1.5,
            hover_before_click_ms: (0, 0),
            post_scroll_delay_ms: (0, 0),
        }
    }
}

/// Sample a randomized duration uniformly within `[min_ms, max_ms]`.
pub fn sample_delay_ms(range: (u64, u64)) -> Duration {
    let (min_ms, max_ms) = if range.0 <= range.1 {
        range
    } else {
        (range.1, range.0)
    };
    if max_ms == 0 {
        return Duration::ZERO;
    }
    if min_ms == max_ms {
        return Duration::from_millis(min_ms);
    }
    Duration::from_millis(fastrand::u64(min_ms..=max_ms))
}

/// Returns `true` for punctuation, whitespace boundaries, or `#` where humans
/// naturally pause slightly longer while typing.
pub fn is_natural_pause_char(ch: char) -> bool {
    matches!(
        ch,
        '\n' | '.'
            | ','
            | '!'
            | '?'
            | ';'
            | ':'
            | '。'
            | '，'
            | '！'
            | '？'
            | '；'
            | '：'
            | '、'
            | '#'
    )
}

/// Generate a multi-step curved pointer trajectory from `from` to `to` with
/// subtle quadratic Bezier curvature and bounded random jitter.
///
/// The returned sequence always contains at least 2 points and ends within
/// `config.mouse_jitter_px.abs().min(2.0)` pixels (per axis) of `to`.
pub fn generate_mouse_trajectory(
    from: PointerPoint,
    to: PointerPoint,
    config: &HumanPacingConfig,
) -> Vec<PointerPoint> {
    let min_steps = config.mouse_steps.0.max(2);
    let max_steps = config.mouse_steps.1.max(min_steps);
    let steps = if min_steps == max_steps {
        min_steps
    } else {
        fastrand::usize(min_steps..=max_steps)
    };

    let dx = to.x - from.x;
    let dy = to.y - from.y;
    let dist = (dx * dx + dy * dy).sqrt();

    // Subtle perpendicular bow for natural curved hand motion.
    let bow_limit = (dist * 0.12).clamp(0.0, 48.0);
    let bow = if bow_limit > 0.5 {
        (fastrand::f64() * 2.0 - 1.0) * bow_limit
    } else {
        0.0
    };
    let (perp_x, perp_y) = if dist > 1e-3 {
        (-dy / dist, dx / dist)
    } else {
        (0.0, 0.0)
    };

    let ctrl_x = (from.x + to.x) * 0.5 + perp_x * bow;
    let ctrl_y = (from.y + to.y) * 0.5 + perp_y * bow;

    let jitter = config.mouse_jitter_px.abs();
    let landing_jitter = jitter.min(2.0);

    let mut points = Vec::with_capacity(steps);
    for i in 1..=steps {
        let t = i as f64 / steps as f64;
        // Ease-in-out timing curve (smoothstep) for human acceleration/deceleration.
        let eased = t * t * (3.0 - 2.0 * t);
        let inv = 1.0 - eased;

        let base_x = inv * inv * from.x + 2.0 * inv * eased * ctrl_x + eased * eased * to.x;
        let base_y = inv * inv * from.y + 2.0 * inv * eased * ctrl_y + eased * eased * to.y;

        let (jx, jy) = if i == steps {
            if landing_jitter > 0.0 {
                (
                    (fastrand::f64() * 2.0 - 1.0) * landing_jitter,
                    (fastrand::f64() * 2.0 - 1.0) * landing_jitter,
                )
            } else {
                (0.0, 0.0)
            }
        } else if jitter > 0.0 {
            (
                (fastrand::f64() * 2.0 - 1.0) * jitter,
                (fastrand::f64() * 2.0 - 1.0) * jitter,
            )
        } else {
            (0.0, 0.0)
        };

        points.push(PointerPoint::new(
            (base_x + jx).max(0.0),
            (base_y + jy).max(0.0),
        ));
    }

    points
}

/// Stateful helper that executes human-paced pointer, scroll, hover, click,
/// and character-by-character typing interactions against any [`BrowserDriver`].
#[derive(Debug)]
pub struct HumanInteractor {
    config: HumanPacingConfig,
    pointer: Mutex<PointerPoint>,
}

impl HumanInteractor {
    pub fn new(config: HumanPacingConfig) -> Self {
        Self {
            config,
            pointer: Mutex::new(PointerPoint::new(120.0, 120.0)),
        }
    }

    pub fn config(&self) -> &HumanPacingConfig {
        &self.config
    }

    pub fn current_pointer(&self) -> PointerPoint {
        *self.pointer.lock().expect("pointer lock poisoned")
    }

    /// Sleep for a randomized natural interval between high-level actions.
    pub async fn pause_between_actions(&self) {
        sleep_if_nonzero(sample_delay_ms(self.config.action_delay_ms)).await;
    }

    /// Move the mouse pointer along a curved multi-step trajectory to `target`.
    pub async fn move_mouse_to(
        &self,
        driver: &dyn BrowserDriver,
        target: PointerPoint,
    ) -> BrowserResult<Vec<PointerPoint>> {
        let from = self.current_pointer();
        let trajectory = generate_mouse_trajectory(from, target, &self.config);

        for point in &trajectory {
            driver.move_mouse(point.x, point.y).await?;
            sleep_if_nonzero(sample_delay_ms(self.config.mouse_step_delay_ms)).await;
        }

        if let Some(last) = trajectory.last().copied() {
            *self.pointer.lock().expect("pointer lock poisoned") = last;
        }

        Ok(trajectory)
    }

    /// Scroll an element into view, move pointer naturally onto it, hover briefly,
    /// and click at the landed coordinates.
    pub async fn click_selector_human(
        &self,
        driver: &dyn BrowserDriver,
        selector: &str,
    ) -> BrowserResult<PointerPoint> {
        debug!(selector, "human click: scroll into view");
        driver.scroll_into_view(selector).await?;
        sleep_if_nonzero(sample_delay_ms(self.config.post_scroll_delay_ms)).await;

        let (cx, cy) = driver.element_center(selector).await?;
        let trajectory = self
            .move_mouse_to(driver, PointerPoint::new(cx, cy))
            .await?;

        sleep_if_nonzero(sample_delay_ms(self.config.hover_before_click_ms)).await;

        let click_point = trajectory
            .last()
            .copied()
            .unwrap_or_else(|| PointerPoint::new(cx, cy));
        driver.click_at(click_point.x, click_point.y).await?;
        Ok(click_point)
    }

    /// Type text character-by-character with variable cadence, natural punctuation
    /// and newline rhythm, and occasional micro-pauses.
    pub async fn type_text_human(
        &self,
        driver: &dyn BrowserDriver,
        text: &str,
    ) -> BrowserResult<()> {
        for ch in text.chars() {
            if ch == '\n' {
                driver.press_key("Enter").await?;
            } else {
                let mut buf = [0u8; 4];
                let s = ch.encode_utf8(&mut buf);
                driver.type_char(s).await?;
            }

            sleep_if_nonzero(sample_delay_ms(self.config.keystroke_delay_ms)).await;

            if is_natural_pause_char(ch) {
                sleep_if_nonzero(sample_delay_ms(self.config.punctuation_pause_ms)).await;
            } else if self.config.micro_pause_probability > 0.0
                && fastrand::f64() < self.config.micro_pause_probability
            {
                sleep_if_nonzero(sample_delay_ms(self.config.micro_pause_ms)).await;
            }
        }
        Ok(())
    }

    /// Focus an input/editor element human-like, clear existing contents, and type
    /// `text` character-by-character.
    pub async fn clear_and_type_human(
        &self,
        driver: &dyn BrowserDriver,
        selector: &str,
        text: &str,
    ) -> BrowserResult<()> {
        self.click_selector_human(driver, selector).await?;
        driver.clear_active_input().await?;
        sleep_if_nonzero(sample_delay_ms(self.config.keystroke_delay_ms)).await;
        self.type_text_human(driver, text).await
    }
}

async fn sleep_if_nonzero(duration: Duration) {
    if !duration.is_zero() {
        tokio::time::sleep(duration).await;
    }
}
