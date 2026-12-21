//! The common spawn path may not reseat the player or remove a previous car
//! while the player is already in a vehicle.
pub(crate) const fn blocks_spawn(auto_sit: bool, delete_previous: bool, occupied: bool) -> bool {
    occupied && (auto_sit || delete_previous)
}

#[cfg(test)]
mod tests {
    use super::blocks_spawn;

    #[test]
    fn seated_auto_sit_is_blocked_with_or_without_delete() {
        assert!(blocks_spawn(true, false, true));
        assert!(blocks_spawn(true, true, true));
    }

    #[test]
    fn delete_is_blocked_while_seated_even_without_auto_sit() {
        assert!(blocks_spawn(false, true, true));
    }

    #[test]
    fn on_foot_and_non_mutating_spawns_still_work() {
        for sit in [false, true] {
            for delete in [false, true] {
                assert!(!blocks_spawn(sit, delete, false));
            }
        }
        assert!(!blocks_spawn(false, false, true));
    }
}
