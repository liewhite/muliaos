//! 拒绝：请求本身不成立（没有权限、名字被占、格式不对），把原因说给提出的人。其余错误都是平台自己的问题。

use anyhow::Result;
use rusqlite::Transaction;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct Refused(pub String);

/// 拒绝并返回。
#[macro_export]
macro_rules! refuse {
    ($($arg:tt)*) => { return Err($crate::refused::Refused(format!($($arg)*)).into()) };
}

/// 把拒绝和平台自己的错误分开。
pub fn sort<T>(result: Result<T>) -> Result<Result<T, Refused>> {
    match result {
        Ok(value) => Ok(Ok(value)),
        Err(e) => e.downcast::<Refused>().map(Err),
    }
}

/// 在事务里试一件事：被拒绝就撤回它写下的，事务接着用。
pub fn attempt<T>(tx: &Transaction, work: impl FnOnce(&Transaction) -> Result<T>) -> Result<Result<T, Refused>> {
    tx.execute_batch("SAVEPOINT attempt")?;
    let done = sort(work(tx))?;
    let end = if done.is_ok() { "RELEASE attempt" } else { "ROLLBACK TO attempt; RELEASE attempt" };
    tx.execute_batch(end)?;
    Ok(done)
}
