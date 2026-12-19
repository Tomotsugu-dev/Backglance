//! Linux stub: browser URL reading is not implemented yet and always returns `None`.

use super::browsers::BrowserKind;
use crate::capture::focus::WindowInfo;

pub(super) fn read_url(_window: &WindowInfo, _kind: BrowserKind) -> Option<String> {
    None
}
