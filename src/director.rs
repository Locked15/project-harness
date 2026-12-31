//! Limits on background exchanges, subordinate to the player.
#[derive(Default)]
pub struct Ambient {
    remaining: u8,
    player: bool,
}
impl Ambient {
    pub fn begin(&mut self) {
        if !self.player {
            self.remaining = 2;
        }
    }
    pub fn take_line(&mut self) -> bool {
        if self.remaining == 0 || self.player {
            return false;
        }
        self.remaining -= 1;
        true
    }
    pub fn player_start(&mut self) {
        self.player = true;
        self.remaining = 0;
    }
    pub fn player_stop(&mut self) {
        self.player = false;
    }
}
