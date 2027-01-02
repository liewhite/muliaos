//! secret 的几种存法、请用户填写和解开、签名、脚本审批。

mod common;

use std::fs;

use base64::prelude::{BASE64_STANDARD, Engine};
use common::model::Answer;
use common::page::Page;
use common::world::World;
use muliao_server::execution::SecretSource;
use muliao_server::sessions::{self, SessionId, Snapshot};
use muliao_server::signing::{Algorithm, Key};
use muliao_server::tools::{Ending, Output};
use muliao_server::vault::Purpose;
use serde_json::{Value, json};

fn vectors() -> Value {
    serde_json::from_str(include_str!("../../server/src/signing/vectors.json")).unwrap()
}

fn boxed() -> Value {
    json!({ "rp": "muliao.example", "credential": "abc", "iv": "AAAA", "ciphertext": "BBBB" })
}

fn new(name: &str, usage: &str, value: Value) -> Value {
    json!({ "name": name, "description": "说明", "usage": usage, "value": value, "owner": null })
}

fn outputs(done: &Snapshot) -> Vec<Output> {
    let all = done.entries.iter().flat_map(|e| &e.calls);
    all.map(|p| {
        let sessions::Progress::Done { output } = p else { panic!("still open: {p:?}") };
        output.clone()
    })
    .collect()
}

/// 现在的那张卡，和答它的接口要的。
fn card(w: &World, page: &Page, id: SessionId) -> (Value, String, Value) {
    w.waits(id);
    let todo = page.get("overview")["todos"][0].clone();
    assert_eq!(todo["session"], id.to_string());
    (
        todo["card"].clone(),
        format!("sessions/{id}/answer"),
        json!({ "item": todo["item"], "position": todo["position"], "mark": todo["mark"] }),
    )
}

fn reply(w: &World, page: &Page, id: SessionId, reply: Value) -> Result<Value, (u16, String)> {
    let (_, path, mut body) = card(w, page, id);
    body["reply"] = reply;
    page.post(&path, body)
}

fn never_stored(w: &World, secrets: &[&str]) {
    for file in ["data/muliao.db", "data/muliao.db-wal"] {
        let bytes = fs::read(w.dir.path().join(file)).unwrap_or_default();
        for secret in secrets {
            assert!(!bytes.windows(secret.len()).any(|w| w == secret.as_bytes()), "{secret} is in {file}");
        }
    }
}

#[test]
fn the_user_fills_in_and_unlocks_secrets() {
    let shell =
        |command: &str, secrets: Value| ("run_shell", json!({ "command": command, "timeout": 20, "secrets": secrets }));
    let w = World::new(move |n, _| match n {
        0 => Answer::Call(vec![("request_secret", json!({ "key": "TOKEN", "description": "去后台拿" }))]),
        1 => Answer::Call(vec![shell("echo \"$TOKEN\" | rev; echo \"$LOCKED\" | rev", json!(["TOKEN", "LOCKED"]))]),
        2 => Answer::Call(vec![shell("echo $PLAIN \"$LOCKED\" | rev", json!(["PLAIN", "LOCKED"]))]),
        3 => Answer::Call(vec![shell("echo \"$LOCKED\" | rev", json!(["LOCKED"]))]),
        4 => Answer::Call(vec![("request_secret", json!({ "key": "TOKEN", "description": "再来" }))]),
        5 => Answer::Call(vec![
            ("vault_set", json!({ "key": "MINE", "value": "given-in-chat", "description": "x" })),
            ("vault_set", json!({ "key": "LOCKED", "value": "other", "description": "x" })),
            shell("true", json!(["SIGN_ONLY"])),
        ]),
        _ => Answer::Say("好"),
    });
    let page = Page::login(&w);
    let pair = json!({ "kind": "server", "text": vectors()["ethKey"], "algorithm": "secp256k1" });
    page.post("secrets", new("LOCKED", "shell", json!({ "kind": "passkey", "sealed": boxed() }))).unwrap();
    page.post("secrets", new("PLAIN", "shell", json!({ "kind": "plain", "text": "open" }))).unwrap();
    page.post("secrets", new("SIGN_ONLY", "sign", pair)).unwrap();
    page.refused("secrets", new("BAD", "sign", json!({ "kind": "server", "text": "x" })), "密钥对");
    assert_eq!(page.get("passkeys"), json!([{ "rp": "muliao.example", "credential": "abc" }]));
    let agent = w.add("管家", json!({ "allow": ["use:secret:*", "write:secret:LOCKED"] }));
    let id = w.open_with(agent, "开始");

    let (asked, ..) = card(&w, &page, id);
    assert_eq!((&asked["kind"], &asked["name"], &asked["replaces"]), (&json!("secret"), &json!("TOKEN"), &Value::Null));
    assert!(reply(&w, &page, id, json!({ "kind": "approved", "always": true })).is_err());
    assert!(reply(&w, &page, id, json!({ "kind": "secret", "value": { "kind": "plain", "text": "x" } })).is_err());
    reply(&w, &page, id, json!({ "kind": "secret", "value": { "kind": "server", "text": "filled-value" } })).unwrap();

    let (asked, ..) = card(&w, &page, id);
    assert_eq!((&asked["kind"], &asked["secrets"][0]["name"]), (&json!("unlock"), &json!("LOCKED")));
    assert_eq!(asked["secrets"][0]["sealed"], boxed());
    let values = json!({ "LOCKED": "unlocked-value" });
    assert!(reply(&w, &page, id, json!({ "kind": "unlocked", "values": {} })).is_err());
    reply(&w, &page, id, json!({ "kind": "unlocked", "values": values })).unwrap();
    // 上次只准了一次，这次又问；准一小时，之后就不问了
    reply(&w, &page, id, json!({ "kind": "unlocked", "values": values, "minutes": 60 })).unwrap();
    let (asked, ..) = card(&w, &page, id);
    assert_eq!((&asked["kind"], &asked["replaces"]), (&json!("secret"), &json!({ "usage": "shell", "locked": false })));
    reply(&w, &page, id, json!({ "kind": "declined", "reason": "没有" })).unwrap();

    let done = w.rest(id);
    let out = outputs(&done);
    let rev = |text: &str| text.chars().rev().collect::<String>();
    assert_eq!(out[0].text, "已存 TOKEN。");
    assert!(out[1].text.contains(&format!("{}\n{}", rev("filled-value"), rev("unlocked-value"))), "{out:?}");
    assert!(
        out[2].text.contains(&rev("open unlocked-value")) && out[3].text.contains(&rev("unlocked-value")),
        "{out:?}"
    );
    assert!(out[4].text.contains("没有") && !out[5].ending.is_error(), "{out:?}");
    assert!(
        out[6].ending.is_error()
            && out[6].text.contains("passkey")
            && out[7].ending.is_error()
            && out[7].text.contains("只能签名")
    );
    never_stored(&w, &["filled-value", "unlocked-value", vectors()["ethKey"].as_str().unwrap()]);
    let seen = page.get(&format!("sessions?q={}", "given-in-chat"));
    assert!(!seen.to_string().contains("given-in-chat") || seen["sessions"] == json!([]), "{seen}");

    // 没法当场问的，只有准许过才行；服务端重启就作废
    let issue = |w: &World| w.server.block(w.server.vault.issue(agent, vec!["LOCKED".into()], Purpose::Command));
    let refs = issue(&w).unwrap();
    assert!(w.server.block(w.server.vault.reveal(refs.clone())).is_ok());
    let w = w.restart_server();
    assert!(issue(&w).unwrap_err().to_string().contains("passkey"));
    assert!(w.server.block(w.server.vault.reveal(refs)).is_err());
    let page = Page::login(&w);
    let lend = json!({ "kind": "lend", "agent": agent.to_string(), "sealed": boxed(), "value": "lent", "minutes": 5 });
    page.refused("secrets/PLAIN", lend.clone(), "已经换过");
    page.post("secrets/LOCKED", lend.clone()).unwrap();
    assert!(issue(&w).is_ok());
    let lent = |page: &Page| {
        let all = page.get("resources")["secrets"].as_array().unwrap().clone();
        all.into_iter().find(|s| s["name"] == "LOCKED").unwrap()["lent"].clone()
    };
    let (one, of) = (lent(&page)[0]["id"].clone(), lent(&page)[0]["agent"]["name"].clone());
    assert_eq!(of, "管家");
    page.post("secrets/LOCKED", json!({ "kind": "take_back", "id": one })).unwrap();
    assert!(issue(&w).is_err() && lent(&page) == json!([]));
    page.post("secrets/LOCKED", lend.clone()).unwrap();
    // 换了值，解开过的旧值就不算了
    let mut other = boxed();
    other["iv"] = json!("CCCC");
    page.post(
        "secrets/LOCKED",
        json!({ "kind": "set", "usage": "shell", "value": { "kind": "passkey", "sealed": other } }),
    )
    .unwrap();
    assert!(issue(&w).is_err());
    page.refused("secrets/LOCKED", lend, "已经换过");
}

#[test]
fn keys_sign_without_leaving() {
    let sign = |key: &str| {
        (
            "sign",
            json!({ "key": key, "content": { "kind": "eth_message", "message": vectors()["personalText"]["message"] } }),
        )
    };
    let w = World::new(move |n, _| match n {
        0 => Answer::Call(vec![
            sign("HOT"),
            sign("SSH_CA"),
            ("vault_list", json!({})),
            ("ssh_certificate", json!({ "logins": ["root@box"], "minutes": 5 })),
            ("ssh_certificate", json!({ "logins": ["root"] })),
        ]),
        1 => Answer::Call(vec![sign("COLD")]),
        2 => Answer::Call(vec![("ssh_certificate", json!({ "logins": ["a@b"], "ca": "COLD_CA" }))]),
        _ => Answer::Say("好"),
    });
    let (page, v) = (Page::login(&w), vectors());
    let (eth, ca) = (v["ethKey"].as_str().unwrap(), v["openssh"]["private"].as_str().unwrap());
    let server = |text: &str, algorithm| json!({ "kind": "server", "text": text, "algorithm": algorithm });
    let passkey = |algorithm, address: &Value| json!({ "kind": "passkey", "sealed": boxed(), "identity": { "algorithm": algorithm, "address": address } });
    let eth_address = json!(v["ethAddress"].as_str().unwrap().to_lowercase());
    page.post("secrets", new("HOT", "sign", server(eth, "secp256k1"))).unwrap();
    page.post("secrets", new("COLD", "sign", passkey("secp256k1", &eth_address))).unwrap();
    page.post("secrets", new("SSH_CA", "sign", server(ca, "ed25519"))).unwrap();
    page.post("secrets", new("COLD_CA", "sign", passkey("ed25519", &v["openssh"]["address"]))).unwrap();
    page.refused("secrets/HOT", json!({ "kind": "edit", "usage": "shell" }), "只能签名");
    let agent = w.add("签名", json!({ "allow": ["use:secret:*"] }));
    let id = w.open_with(agent, "签");

    // 替浏览器签：钥匙在它手里，字节由服务端给
    let browser = |key: Key| {
        let (_, path, body) = card(&w, &page, id);
        let at = jiff::Timestamp::now().as_second();
        let of = format!("item={}&position={}&mark={}", body["item"], body["position"], body["mark"].as_str().unwrap());
        let bytes = page.get(&format!("sessions/{id}/to_sign?{of}&at={at}"));
        let bytes = BASE64_STANDARD.decode(bytes.as_str().unwrap()).unwrap();
        let answer = |signature: Vec<u8>, at: i64| {
            let signature = BASE64_STANDARD.encode(signature);
            let reply = json!({ "kind": "signed", "at": at, "signature": signature });
            page.post(
                &path,
                json!({ "item": body["item"], "position": body["position"], "mark": body["mark"], "reply": reply }),
            )
        };
        assert!(answer(vec![1; 65], at).is_err());
        assert!(answer(key.sign(&bytes).unwrap(), at - 3600).is_err());
        answer(key.sign(&bytes).unwrap(), at).unwrap();
    };
    let (asked, ..) = card(&w, &page, id);
    assert_eq!((&asked["kind"], &asked["key"]), (&json!("sign"), &json!("COLD")));
    assert!(asked["rows"].to_string().contains(v["personalText"]["message"].as_str().unwrap()), "{asked}");
    browser(Key::read(Algorithm::Secp256k1, eth).unwrap());
    browser(Key::read(Algorithm::Ed25519, ca).unwrap());

    let out = outputs(&w.rest(id));
    let signature = v["personalText"]["sig"].as_str().unwrap();
    assert!(
        out[2].text.contains(v["openssh"]["address"].as_str().unwrap()) && !out[2].text.contains("PRIVATE"),
        "{out:?}"
    );
    assert!(out[0].text.contains(signature) && out[5].text.contains(signature), "{out:?}");
    assert!(out[1].ending.is_error() && out[4].ending.is_error() && out[4].text.contains("账户@主机"), "{out:?}");
    for done in [&out[3], &out[6]] {
        assert!(!done.ending.is_error() && done.text.contains("证书已签好"), "{done:?}");
        let path = done.text.split("钥匙：").nth(1).unwrap().split('（').next().unwrap();
        let seen = std::process::Command::new("ssh-keygen").args(["-L", "-f", &format!("{path}-cert.pub")]).output();
        assert!(String::from_utf8_lossy(&seen.unwrap().stdout).contains("user certificate"));
        let public = std::process::Command::new("ssh-keygen").args(["-y", "-f", path]).output().unwrap();
        assert!(public.status.success(), "{public:?}");
        fs::remove_file(path).unwrap();
        fs::remove_file(format!("{path}-cert.pub")).unwrap();
    }
    never_stored(&w, &[eth, "OPENSSH PRIVATE KEY"]);
}

#[test]
fn the_user_approves_scripts() {
    let write = |path: &str, text: &str| ("resource_write", json!({ "resource": path, "content": text }));
    let run = |args: Value| ("skill_run", json!({ "skill": "ops", "script": "go.sh", "args": args, "timeout": 20 }));
    let w = World::new(move |n, _| match n {
        0 => Answer::Call(vec![
            write("skill/ops", "---\ndescription: x\n---\n"),
            write("skill/ops/go.sh", "#!/bin/sh\necho ran $1\n"),
            (
                "resource_edit",
                json!({ "resource": "skill/ops", "edits": [{ "old_text": "description: x", "new_text": "description: x\napproval: [go.sh]" }] }),
            ),
            run(json!(["a"])),
        ]),
        1 => Answer::Call(vec![run(json!(["a"]))]),
        2 => Answer::Call(vec![run(json!(["a"]))]),
        3 => Answer::Call(vec![run(json!(["b"]))]),
        _ => Answer::Say("好"),
    });
    let page = Page::login(&w);
    let id = w.open("跑");
    let (asked, ..) = card(&w, &page, id);
    assert!(asked["kind"] == "approval" && asked["what"].as_str().unwrap().contains("echo ran $1"), "{asked}");
    reply(&w, &page, id, json!({ "kind": "approved", "always": false })).unwrap();
    reply(&w, &page, id, json!({ "kind": "approved", "always": true })).unwrap();
    // 第三次一样，没问；第四次参数不同
    reply(&w, &page, id, json!({ "kind": "declined", "reason": "别" })).unwrap();
    let out = outputs(&w.rest(id));
    assert!(out[3..6].iter().all(|o| o.text.contains("ran a")), "{out:?}");
    assert!(out[6].ending == Ending::Declined && out[6].text.contains('别'), "{out:?}");
    let grants = page.get("skills/ops")["grants"].clone();
    assert_eq!(
        (&grants[0]["script"], &grants[0]["current"], grants.as_array().unwrap().len()),
        (&json!("go.sh"), &json!(true), 1)
    );
    page.post("resource", json!({ "kind": "revoke_grant", "id": grants[0]["id"] })).unwrap();
    assert_eq!(page.get("skills/ops")["grants"], json!([]));
}

#[test]
fn a_card_is_answered_as_it_was_seen() {
    let request = || ("request_secret", json!({ "key": "TOKEN", "description": "填" }));
    let w = World::new(move |n, _| match n {
        0 | 2 => Answer::Call(vec![request()]),
        _ => Answer::Say("好"),
    });
    let page = Page::login(&w);
    let fill = json!({ "kind": "secret", "value": { "kind": "server", "text": "v" } });
    let locked = json!({ "kind": "passkey", "sealed": boxed() });
    let id = w.open("要");
    // 卡出来以后，同名的有了
    w.waits(id);
    page.post("secrets", new("TOKEN", "scripts", locked)).unwrap();
    let (_, path, mut stale) = card(&w, &page, id);
    assert!(reply(&w, &page, id, fill.clone()).unwrap_err().1.contains("TOKEN"));
    reply(&w, &page, id, json!({ "kind": "declined", "reason": "" })).unwrap();
    // 用途和锁沿用原来的
    w.rest(id);
    let me = format!("agents/{}", w.agent);
    let allow = json!({ "allow": ["use:secret:TOKEN", "write:secret:TOKEN"] });
    let version = page.get(&me)["version"].clone();
    page.post(&me, json!({ "kind": "edit", "version": version, "change": allow })).unwrap();
    w.send(id, "再来");
    let (asked, ..) = card(&w, &page, id);
    assert_eq!(
        (&asked["usage"], &asked["replaces"]),
        (&json!("scripts"), &json!({ "usage": "scripts", "locked": true }))
    );
    stale["reply"] = fill.clone();
    assert!(page.post(&path, stale).is_err(), "an old card answers nothing");
    let (_, path, mut body) = card(&w, &page, id);
    body["mark"] = json!("another");
    body["reply"] = fill.clone();
    page.refused(&path, body, "另一张");
    reply(&w, &page, id, fill).unwrap();
    w.rest(id);
    let all = page.get("resources")["secrets"].clone();
    assert_eq!((&all[0]["usage"], &all[0]["lock"]["kind"]), (&json!("scripts"), &json!("server")));
}
