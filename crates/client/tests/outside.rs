//! 用到外部服务的：网页工具。

mod common;

use common::model::{Answer, last_results};
use common::world::World;
use serde_json::json;

#[test]
fn agents_search_and_read_the_web_but_not_the_inside_of_our_network() {
    let w = World::new(|n, body| match n {
        0 => Answer::Call(vec![
            ("web_search", json!({ "query": "天气" })),
            ("web_fetch", json!({ "url": "https://good.example/a" })),
            ("web_fetch", json!({ "url": "http://localhost/v1/models" })),
            ("web_fetch", json!({ "url": "http://169.254.169.254/latest/meta-data" })),
            ("web_fetch", json!({ "url": "file:///etc/passwd" })),
        ]),
        _ => {
            let results = last_results(body);
            let [found, page, inside, metadata, file] = &results[..] else { panic!("{results:?}") };
            assert!(found.contains("\"summary\": \"天气\"") && found.contains("\"published\": null"), "{found}");
            assert!(page.contains("不可信") && page.ends_with("# 好网页\n\n正文"), "{page}");
            for refused in [inside, metadata] {
                assert!(refused.contains("抓不到") && refused.contains("不在公网上"), "{refused}");
            }
            assert!(file.contains("http 和 https"), "{file}");
            Answer::Say("好了")
        }
    });
    let id = w.open("查一查");
    w.rest(id);
    assert_eq!(w.model.requests().len(), 2);
}
