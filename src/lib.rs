//! Snaglist: a small language for checking a finished program from the outside.

pub mod ast;
pub mod cage;
pub mod cli;
pub mod exec;
pub mod http;
pub mod inputs;
pub mod parser;
pub mod report;
pub mod runner;
pub mod seal;
pub mod service;
pub mod text;

pub use parser::parse;
