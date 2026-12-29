//! Cells: walls around programs that nobody has to trust.
use crate::fs::{Mount, MOUNTS};
use alloc::sync::Arc;
use alloc::vec::Vec;

/// The cell of the program that runs here. 0: none.
pub fn here() -> u16 {
    0
}
/// The mounts the caller sees; the root comes first.
pub fn mounts() -> Vec<Arc<Mount>> {
    MOUNTS.lock().clone()
}
