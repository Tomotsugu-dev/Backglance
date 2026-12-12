//! 同步文件的端到端加密（ADR-0023）。不读写数据库，也不访问云端。

mod envelope;
mod file;
mod key;
