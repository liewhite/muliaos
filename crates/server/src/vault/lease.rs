//! 用户用 passkey 解开的值：只在内存里，到时就没，服务端重启也没。

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use uuid::Uuid;

use crate::agents::AgentId;

/// 只给那一次调用的留多久：客户端可能离线，派发要等它回来。
const ONCE: Duration = Duration::from_secs(24 * 3600);

#[derive(Clone, Default)]
pub struct Leases(Arc<Mutex<BTreeMap<Uuid, Lease>>>);

struct Lease {
    agent: AgentId,
    values: BTreeMap<String, String>,
    until: Instant,
    /// 到期之前这个 agent 随时能用，不只是那一次调用
    standing: bool,
}

impl Leases {
    fn all(&self) -> MutexGuard<'_, BTreeMap<Uuid, Lease>> {
        let mut all = self.0.lock().expect("no code panics while holding the leases");
        all.retain(|_, lease| lease.until > Instant::now());
        all
    }

    /// `standing`：在这么久之内随时能用；没有就只给这一次。
    pub fn add(&self, agent: AgentId, values: BTreeMap<String, String>, standing: Option<Duration>) -> Uuid {
        let id = Uuid::new_v4();
        let lease =
            Lease { agent, values, until: Instant::now() + standing.unwrap_or(ONCE), standing: standing.is_some() };
        self.all().insert(id, lease);
        id
    }

    /// 哪一份里有它：给这次调用的 `mine`，或随时能用的。
    pub fn holding(&self, agent: AgentId, name: &str, mine: Option<Uuid>) -> Option<Uuid> {
        let all = self.all();
        let fits = |(id, lease): &(&Uuid, &Lease)| {
            lease.agent == agent && lease.values.contains_key(name) && (lease.standing || Some(**id) == mine)
        };
        all.iter().filter(fits).max_by_key(|(_, lease)| lease.until).map(|(id, _)| *id)
    }

    pub fn value(&self, id: Uuid, agent: AgentId, name: &str) -> Option<String> {
        self.all().get(&id).filter(|lease| lease.agent == agent)?.values.get(name).cloned()
    }

    /// 一段时间里随时能用的：编号、给谁、哪些、还有多久。
    pub fn standing(&self) -> Vec<(Uuid, AgentId, Vec<String>, Duration)> {
        let left = |lease: &Lease| lease.until.saturating_duration_since(Instant::now());
        let standing = |(id, lease): (&Uuid, &Lease)| {
            lease.standing.then(|| (*id, lease.agent, lease.values.keys().cloned().collect(), left(lease)))
        };
        self.all().iter().filter_map(standing).collect()
    }

    /// 收回一份准许里的这一个；已经没有了返回 false。
    pub fn take_back(&self, id: Uuid, name: &str) -> bool {
        self.all().get_mut(&id).is_some_and(|lease| lease.values.remove(name).is_some())
    }

    /// 值换过了，解开的旧值作废。
    pub fn forget(&self, name: &str) {
        self.all().values_mut().for_each(|lease| drop(lease.values.remove(name)));
    }
}
