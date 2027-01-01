//! Likes of the catalogs (`folderfox_services::likes_store`) as a GPUI global.

use std::ops::{Deref, DerefMut};

pub use folderfox_services::likes_store::*;

/// `folderfox_services::likes_store::LikesState` shared by all windows.
#[derive(Default)]
pub struct LikesState(folderfox_services::likes_store::LikesState);

impl gpui_kit::Global for LikesState {}

impl Deref for LikesState {
    type Target = folderfox_services::likes_store::LikesState;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl DerefMut for LikesState {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0
    }
}
