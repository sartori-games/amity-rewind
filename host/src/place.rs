//! A console at a frame, for the frontend to go back to within the match or the frame it is in. The player's own saves
//! are plain states (`Core::save_state`).

use crate::core::{Core, CoreError};

/// The memory card is not in the core's state: going back over a frame that wrote it would leave the writes, and the
/// replay would read them early. Its buffers are kept for the next `keep`.
#[derive(Clone, Default)]
pub struct Place {
    pub state: Vec<u8>,
    card: Vec<u8>,
}

impl Place {
    /// Takes down where `core` is.
    pub fn keep(&mut self, core: &mut Core) -> Result<(), CoreError> {
        core.save_for_rollback(&mut self.state)?;
        self.card.clear();
        self.card.extend_from_slice(core.save_ram());
        Ok(())
    }

    /// Puts `core` back exactly there, its picture too.
    pub fn go_back(&self, core: &mut Core) -> Result<(), CoreError> {
        core.restore(&self.state, &self.card)
    }
}
