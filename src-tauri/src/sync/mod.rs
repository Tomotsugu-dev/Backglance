pub(crate) mod backend_switch;
pub mod cloud;
// TODO: once the sync engine uses this module, every function in it has a caller and
// `expect` warns. Delete this line then.
#[cfg_attr(
    not(test),
    expect(dead_code, reason = "not used by the sync engine yet")
)]
pub(crate) mod encryption;
pub mod engine;
pub mod file_name;
mod local_key;
pub mod payload;
