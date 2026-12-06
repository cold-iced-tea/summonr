//! `summonr possess` / `summonr launch`: run, list, and end familiar possessions.
use crate::grammar::Op;
use crate::rpc::{Client, RpcErr};
use crate::util::Paths;

pub(crate) fn command(_op: &Op, _paths: &Paths, _client: &mut Client) -> Result<i32, RpcErr> {
    Err(RpcErr::new(
        "not_implemented",
        11,
        "possession launcher is pending Task 3",
    ))
}
