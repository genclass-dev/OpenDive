// The private mark OpenDive puts on every input event it injects, and the rule that tells the
// user's own input apart from it.
// Invariants: every SendInput event carries `MAGIC` in dwExtraInfo; the low-level hooks report
// an event unless it is both flagged injected by the OS and carries `MAGIC`. Pure.

/// Value written to `dwExtraInfo` of injected events ("ODiv" in ASCII with the top bit set so
/// it cannot be mistaken for a pen or touch signature, which use 0xFF515700).
pub const MAGIC: usize = 0xCF44_6976;

/// True when a hooked event came from the user (or from other software), not from OpenDive.
/// `injected` is the OS's LLKHF_INJECTED / LLMHF_INJECTED flag, `extra_info` the event's
/// dwExtraInfo.
pub fn from_user(injected: bool, extra_info: usize) -> bool {
    !(injected && extra_info == MAGIC)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_our_own_tagged_injected_events_are_ignored() {
        assert!(from_user(false, 0));
        assert!(
            from_user(true, 0),
            "input injected by other software counts as the user"
        );
        assert!(
            from_user(true, 0xFF51_5700),
            "pen and touch promoted input counts as the user"
        );
        assert!(
            from_user(false, MAGIC),
            "hardware input is never ours, whatever it carries"
        );
        assert!(!from_user(true, MAGIC));
    }

    #[test]
    fn magic_fits_in_32_bits_so_it_survives_on_every_target() {
        assert!(MAGIC <= u32::MAX as usize);
    }
}
