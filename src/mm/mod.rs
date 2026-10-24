/// Align an address without silently wrapping at the end of address space.
/// Zero and non-power-of-two alignments are invalid.
pub fn align_up(address: usize, alignment: usize) -> Option<usize> {
    if !alignment.is_power_of_two() { return None; }
    address.checked_add(alignment - 1).map(|v| v & !(alignment - 1))
}
