//! Which of a worker's displays plays the wallpaper's sound.
//!
//! A video, stream or web worker runs one player (or web view) per display. With all of them
//! audible the same sound plays several times, slightly out of step, so exactly one is unmuted.

use frame_desktop_host::WallpaperWindow;

/// The audible display of one worker, remembered between iterations of its event loop.
#[derive(Debug, Default)]
pub(crate) struct AudioOwner(Option<String>);

impl AudioOwner {
    /// Picks the audible display among the `windows` that have a player.
    ///
    /// The current one stays while it is present and playing. Otherwise (first call, unplugged,
    /// covered by a fullscreen or maximized window) the sound moves to a display that still
    /// plays, the primary one if possible, and stays there: moving back would jump in the sound a
    /// second time. With every display paused nothing moves.
    pub(crate) fn update(
        &mut self,
        windows: &[WallpaperWindow],
        has_player: impl Fn(&str) -> bool,
        is_paused: impl Fn(&str) -> bool,
    ) -> Option<&str> {
        let displays: Vec<(&str, bool)> = windows
            .iter()
            .map(|w| (w.monitor().device_name.as_str(), w.monitor().is_primary))
            .filter(|(name, _)| has_player(name))
            .collect();
        let next = choose(self.0.as_deref(), &displays, is_paused);
        if next != self.0.as_deref() {
            tracing::debug!(display = ?next, "wallpaper sound moves to another display");
            self.0 = next.map(str::to_string);
        }
        self.0.as_deref()
    }
}

/// [`AudioOwner::update`] on `(name, is_primary)` pairs.
fn choose<'a>(
    current: Option<&str>,
    displays: &[(&'a str, bool)],
    is_paused: impl Fn(&str) -> bool,
) -> Option<&'a str> {
    let current = displays
        .iter()
        .find(|(name, _)| Some(*name) == current)
        .map(|(name, _)| *name);
    if let Some(name) = current
        && !is_paused(name)
    {
        return Some(name);
    }
    let playing = || displays.iter().filter(|(name, _)| !is_paused(name));
    playing()
        .find(|(_, primary)| *primary)
        .or_else(|| playing().next())
        .map(|(name, _)| *name)
        .or(current)
        .or_else(|| {
            displays
                .iter()
                .find(|(_, primary)| *primary)
                .or_else(|| displays.first())
                .map(|(name, _)| *name)
        })
}

#[cfg(test)]
mod tests {
    use super::choose;

    const DISPLAYS: [(&str, bool); 3] = [("a", false), ("b", true), ("c", false)];

    fn pick(current: Option<&str>, paused: &[&str]) -> Option<&'static str> {
        choose(current, &DISPLAYS, |name| paused.contains(&name))
    }

    #[test]
    fn the_primary_display_starts_with_the_sound() {
        assert_eq!(pick(None, &[]), Some("b"));
        assert_eq!(pick(None, &["b"]), Some("a"));
    }

    #[test]
    fn the_sound_leaves_a_paused_display_and_does_not_jump_back() {
        assert_eq!(pick(Some("b"), &["b"]), Some("a"));
        assert_eq!(pick(Some("a"), &[]), Some("a"));
        assert_eq!(pick(Some("a"), &["a"]), Some("b"));
    }

    #[test]
    fn a_removed_display_hands_the_sound_over() {
        assert_eq!(pick(Some("gone"), &[]), Some("b"));
        assert_eq!(choose(Some("b"), &[("a", false)], |_| false), Some("a"));
        assert_eq!(choose(Some("b"), &[], |_| false), None);
    }

    #[test]
    fn with_everything_paused_the_owner_stays() {
        assert_eq!(pick(Some("c"), &["a", "b", "c"]), Some("c"));
        assert_eq!(pick(None, &["a", "b", "c"]), Some("b"));
    }
}
