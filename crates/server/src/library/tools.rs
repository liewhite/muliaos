//! `resource_read`、`resource_write`、`resource_edit`、`resource_delete`、`skill_run`。

use std::num::NonZeroU64;

use muliao_protocol::{Bytes, Expect, WriteFile, WriteFiles};
use schemars::JsonSchema;
use serde::Deserialize;

use super::grants::{self, Script};
use super::{Place, skill, version};
use crate::agents;
use crate::db::Db;
use crate::text::{self, Edit, Listing, Locator, quote};
use crate::tools::{Order, Output, Plan, Problem, Tool, rejected};
use crate::vault::{Deed, Obtained, Purpose, Vault};
use crate::workspace;

pub fn all(db: &Db, vault: &Vault) -> Vec<Tool> {
    vec![
        resource_read(db.clone()),
        resource_write(),
        resource_edit(),
        resource_delete(),
        skill_run(db.clone(), vault.clone()),
    ]
}

fn place(text: &str) -> Result<Place, Problem> {
    text.parse().map_err(rejected)
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ReadArgs {
    /// `memory/me`、`memory/<名字>`、`skill/<名字>`（它的 SKILL.md）或 `skill/<名字>/<文件>`
    resource: String,
    /// 从第几行起（1 起）；不给就从头
    offset: Option<usize>,
    /// 最多几行；不给就是 2000
    limit: Option<usize>,
}

fn resource_read(db: Db) -> Tool {
    Tool::new(
        "resource_read",
        "读你的记忆或 skill（它们不在工作目录里）。输出是 `cat -n` 格式，标题里的 version 在整个覆盖时要用。\
         读 `skill/<名字>` 得到它的 SKILL.md 和其余文件的清单。",
        Order::InTurn,
        move |ReadArgs { resource, offset, limit }, context| {
            let db = db.clone();
            async move {
                let place = place(&resource)?;
                let read = move |tx: &rusqlite::Transaction| {
                    let me = agents::permissions(tx, context.agent)?;
                    let text = super::read(tx, &me, &place)?;
                    let others = match &place {
                        Place::SkillFile { skill, path } if path == skill::MAIN => super::skill_files(tx, skill)?,
                        Place::SkillFile { .. } | Place::Mine | Place::Shared(_) => Vec::new(),
                    };
                    Ok((place, text, others))
                };
                let (place, text, others) = db.read(read).await?;
                let listing = text::list(&text, offset.unwrap_or(1), limit.unwrap_or(2000), 60_000);
                let Listing { body, first, last, total, next } = listing.map_err(rejected)?;
                let version = version(text.as_bytes());
                let mut out = format!("==> {place} lines {first}-{last} of {total}, version {version} <==\n{body}");
                if let Some(next) = next {
                    out += &format!("\n[还有 {} 行；从 offset={next} 继续读]", total - last);
                }
                let others: Vec<_> = others.iter().map(|(path, _)| path).filter(|p| *p != skill::MAIN).collect();
                if !others.is_empty() {
                    out += "\n\n这个 skill 的其余文件：";
                    others.iter().for_each(|path| out += &format!("\n- {path}"));
                }
                Ok(Plan::Answer(out))
            }
        },
    )
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct WriteArgs {
    /// 写哪一份，同 resource_read
    resource: String,
    /// 完整的内容
    content: String,
    /// 已有内容的要给：你看到的 version（resource_read 标题里的）
    version: Option<String>,
}

fn resource_write() -> Tool {
    Tool::new(
        "resource_write",
        "新建或整个覆盖一份记忆或 skill 文件。新 skill 归你，先写 SKILL.md：开头是 --- 包起来的 YAML，\
         至少有 description（写清什么时候该用它）。只改一部分用 resource_edit。",
        Order::InTurn,
        |WriteArgs { resource, content, version }, context| async move {
            let place = place(&resource)?;
            Ok(Plan::commit(move |tx| {
                let me = agents::permissions(tx, context.agent)?;
                super::write(tx, &me, &place, &content, version.as_deref())?;
                Ok(Output::ok(format!("已写入 {place}。")))
            }))
        },
    )
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct EditArgs {
    /// 改哪一份，同 resource_read
    resource: String,
    /// 各处修改，按顺序执行，任何一处失败就都不改
    #[schemars(length(min = 1))]
    edits: Vec<EditItem>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct EditItem {
    /// 要替换的原文，逐字一致，必须恰好出现一次（除非 replace_all）
    old_text: String,
    /// 换成什么；空的表示删掉
    new_text: String,
    /// 替换全部出现
    replace_all: Option<bool>,
}

fn resource_edit() -> Tool {
    Tool::new(
        "resource_edit",
        "改一份记忆或 skill 文件的一部分，成功后回显改动处。",
        Order::InTurn,
        |EditArgs { resource, edits }, context| async move {
            let place = place(&resource)?;
            let edit = |EditItem { old_text, new_text, replace_all }| Edit {
                locator: Locator::Text { old: old_text, all: replace_all.unwrap_or(false) },
                new: new_text,
            };
            let edits: Vec<_> = (1..).zip(edits.into_iter().map(edit)).collect();
            if edits.is_empty() {
                return Err(rejected("edits 不能为空"));
            }
            Ok(Plan::commit(move |tx| {
                let me = agents::permissions(tx, context.agent)?;
                let report = super::edit(tx, &me, &place, &edits)?;
                Ok(Output::ok(format!("edited {place}:\n{report}")))
            }))
        },
    )
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct DeleteArgs {
    /// 删哪一份，同 resource_read；`skill/<名字>` 是整个 skill
    resource: String,
}

fn resource_delete() -> Tool {
    Tool::new(
        "resource_delete",
        "删除一个 skill 文件、整个 skill 或一块共享记忆。不可撤销。",
        Order::InTurn,
        |DeleteArgs { resource }, context| async move {
            let place = place(&resource)?;
            Ok(Plan::commit(move |tx| {
                let me = agents::permissions(tx, context.agent)?;
                Ok(Output::ok(super::remove(tx, &me, &place)?))
            }))
        },
    )
}

// ---- skill_run ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct RunArgs {
    /// skill 名
    skill: String,
    /// 脚本在 skill 里的路径，如 `scripts/deploy.py`；第一行要是 shebang（如 `#!/usr/bin/env python3`）
    script: String,
    /// 传给脚本的参数，原样传入，不经 shell 解析
    #[serde(default)]
    args: Vec<String>,
    /// 作为同名环境变量注入的 secret，可以用只给脚本的（usage = scripts）
    #[serde(default)]
    secrets: Vec<String>,
    /// 前台运行必须给：最多等多少秒，到时结束整组进程
    timeout: Option<NonZeroU64>,
    /// true：后台运行，立即返回任务号；结束时结果作为消息回到这个会话（同 run_shell 的 background）
    #[serde(default)]
    background: bool,
    /// 仅后台：每隔多少秒给你投一条检查（跑了多久、最近的输出）
    heartbeat_seconds: Option<f64>,
}

fn skill_run(db: Db, vault: Vault) -> Tool {
    Tool::new(
        "skill_run",
        "运行 skill 里的脚本，在你的工作目录里执行，没有标准输入；前台（timeout）、后台（background）和返回都同 run_shell。\
         整个 skill 会先放到那台机器上的一个目录，环境变量 SKILL_DIR 是它，里面带 shebang 的文件都可执行；\
         那是一份拷贝，改 skill 用 resource_edit。",
        Order::InTurn,
        move |RunArgs { skill, script, args, secrets, timeout, background, heartbeat_seconds }, context| {
            let (db, vault) = (db.clone(), vault.clone());
            async move {
                let mode = workspace::shell::Mode::of(background, timeout, heartbeat_seconds)?;
                let (agent, name) = (context.agent, skill.clone());
                let open =
                    move |tx: &rusqlite::Transaction| super::open_skill(tx, &agents::permissions(tx, agent)?, &name);
                let (head, files) = db.read(open).await?;
                let Some((_, content)) = files.iter().find(|(path, _)| *path == script) else {
                    return Err(rejected(format!("skill {skill} 里没有脚本 {script}")));
                };
                if !content.starts_with(b"#!") {
                    return Err(rejected(format!("{script} 第一行不是 shebang（如 #!/usr/bin/env python3）")));
                }
                let mut names = secrets;
                names.sort();
                names.dedup();
                let run = Script {
                    agent,
                    skill: skill.clone(),
                    script: script.clone(),
                    args: args.clone(),
                    secrets: names.clone(),
                    files_hash: grants::fingerprint(&files),
                };
                let granted = run.clone();
                let approval =
                    head.approval.contains(&script) && !db.read(move |tx| grants::exists(tx, &granted)).await?;
                let deed = Deed {
                    title: format!("执行 skill {skill} 的脚本 {script}"),
                    what: show(&run, content, &files),
                    approval,
                };
                let secrets = match vault.obtain(&context, names, Purpose::Script, deed).await? {
                    Obtained::Ask(plan) => return Ok(plan),
                    Obtained::Ready { secrets, always } => {
                        // 记多少次都一样，所以准备时就记
                        if always && approval {
                            db.write(move |tx| grants::add(tx, &run)).await?;
                        }
                        secrets
                    }
                };

                // 目录名由内容决定，所以重放多少次都一样，正在用它的脚本也不会被换掉
                let content: String = grants::digest(&files).to_string().chars().take(12).collect();
                let dir = format!(".cache/muliao/skills/{skill}-{content}");
                // 带 shebang 的文件都给执行权限：脚本里常直接调同一 skill 的另一个脚本
                let runnable: String = files
                    .iter()
                    .filter(|(_, content)| content.starts_with(b"#!"))
                    .map(|(path, _)| format!(" \"$SKILL_DIR\"/{}", quote(path)))
                    .collect();
                let file = |(path, content): (String, Vec<u8>)| WriteFile {
                    path: format!("~/{dir}/{path}"),
                    content: Bytes(content),
                    expect: Expect::Anything,
                };
                let copy = WriteFiles { files: files.into_iter().map(file).collect() };
                context.repeat(copy).await.map_err(|e| e.during("把 skill 放到工作目录那台机器上时出错"))?;
                let args: String = args.iter().map(|arg| format!(" {}", quote(arg))).collect();
                let label = format!("skill {skill} 的 {script}{args}");
                let command = format!(
                    "export SKILL_DIR=\"$HOME/{dir}\"; script=\"$SKILL_DIR\"/{}; chmod +x{runnable} && exec \"$script\"{args}",
                    quote(&script)
                );
                Ok(workspace::shell::run(&context.workspace, command, label, mode, secrets))
            }
        },
    )
}

/// 给用户看的：执行什么。内容变了指纹就变，所以批准的总是看到的这一份。
fn show(run: &Script, content: &[u8], files: &[(String, Vec<u8>)]) -> String {
    const MOST: usize = 20_000;
    let words: Vec<_> = [&run.script].into_iter().chain(&run.args).map(|word| quote(word)).collect();
    let secrets = if run.secrets.is_empty() { "不用".into() } else { run.secrets.join("、") };
    let others: Vec<_> = files.iter().map(|(path, _)| path.as_str()).filter(|path| *path != run.script).collect();
    let others = if others.is_empty() { "没有".into() } else { others.join("、") };
    let text = String::from_utf8_lossy(content);
    let hidden = text.chars().count().saturating_sub(MOST);
    let cut =
        if hidden > 0 { format!("（太长，后面还有 {hidden} 字没有显示）\n") } else { String::new() };
    let text: String = text.chars().take(MOST).collect();
    format!(
        "{}\nsecret：{secrets}\n同一个 skill 的其余文件：{others}\n文件指纹：{}\n{cut}\n{text}",
        words.join(" "),
        run.files_hash
    )
}
