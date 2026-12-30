//! Node-compat standard module operations (`zlib`/`crypto`/`url` are omitted on
//! Mini Program to keep `.wasm.br` well within WeChat's 2 MiB subpackage cap).

use nsh_core::element::PropError;

use super::values::{Args, Value};

#[derive(Default)]
pub(super) struct Standard;

impl Standard {
    pub(super) fn call(&self, _op: u32, _args: &Args) -> Result<Value, PropError> {
        Err(PropError(
            "Node standard module operation is not linked into the miniprogram runtime".into(),
        ))
    }
}
