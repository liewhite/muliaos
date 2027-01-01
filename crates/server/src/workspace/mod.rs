//! 工作目录里的工具：执行命令、读写文件。

pub mod browse;
mod files;
pub mod shell;

pub use files::keep;

use crate::tools::Tool;
use crate::vault::Vault;

pub fn tools(vault: &Vault) -> Vec<Tool> {
    vec![
        shell::run_shell(vault.clone()),
        files::read_file(),
        files::write_file(),
        files::edit_file(),
        files::share_file(),
        files::save_attachment(),
    ]
}
