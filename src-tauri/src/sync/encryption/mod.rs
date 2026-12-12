//! End-to-end encryption of sync files (ADR-0023). Nothing here reads or writes the
//! database or talks to the cloud.

mod envelope;
mod file;
mod key;
