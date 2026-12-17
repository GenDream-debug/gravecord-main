//! AltKrispSwitch keeps the optional on/off switch in the mode picker.
//! The main panel button already toggles the last active profile.

use crate::plugins::State;

const ID: &str = "AltKrispSwitch";

fn on(state: &State) -> bool {
    state.is_on(ID)
}

pub(in crate::ui) fn show_noise_switch() -> bool {
    !crate::plugins::bypassed() && crate::plugins::with(on)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_extra_switch_is_opt_in() {
        let mut state = State::default();
        assert!(!on(&state));
        state.set_enabled(ID, true);
        assert!(on(&state));
    }
}
