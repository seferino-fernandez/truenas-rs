//! Argument handling for examples that take only --send.

use std::env;

use truenas_core::ClientBuilder;

use crate::common;

pub(super) fn settings() -> common::ExampleResult<(ClientBuilder, bool)> {
    let mut send = false;
    for arg in env::args().skip(1) {
        if arg != "--send" {
            return Err(format!("unexpected argument {arg:?}; expected --send").into());
        }
        send = true;
    }
    Ok((common::builder()?, send))
}
