use super::*;
use std::collections::BTreeMap;

#[derive(Default)]
pub(super) struct Usage {
    contexts: HashMap<Uuid, (Provider, u64, u64)>,
    limits: BTreeMap<(Provider, u64), (u8, Option<i64>)>,
}

impl Usage {
    pub fn clear_context(&mut self, chat: Uuid) {
        self.contexts.remove(&chat);
    }
    pub fn apply(&mut self, chat: Uuid, provider: Provider, update: UsageUpdate) {
        match update {
            UsageUpdate::Context { used, capacity } => {
                self.contexts.insert(chat, (provider, used, capacity));
            }
            UsageUpdate::Remaining {
                window_minutes,
                percent,
                resets_at,
            } => {
                self.limits
                    .insert((provider, window_minutes), (percent, resets_at));
            }
        }
    }
    pub fn summary(&self, chat: Uuid, provider: Provider, now: i64) -> Option<String> {
        let mut parts = Vec::new();
        if let Some(&(owner, used, capacity)) = self.contexts.get(&chat)
            && owner == provider
            && capacity > 0
        {
            let pct = (used.min(capacity) as f64 * 100. / capacity as f64).round();
            parts.push(format!("Context {pct:.0}% full"));
        }
        for (&(owner, minutes), &(percent, reset)) in &self.limits {
            if owner != provider || reset.is_some_and(|t| t <= now) {
                continue;
            }
            let duration = if minutes % 1440 == 0 {
                format!("{}d", minutes / 1440)
            } else if minutes % 60 == 0 {
                format!("{}h", minutes / 60)
            } else {
                format!("{minutes}m")
            };
            parts.push(format!("{duration} · {percent}% left"));
        }
        (!parts.is_empty()).then(|| parts.join("   /   "))
    }
}

#[test]
fn context_is_local_to_the_chat_and_limits_expire_across_chats() {
    let mut usage = Usage::default();
    let chat = Uuid::new_v4();
    usage.apply(
        chat,
        Provider::Codex,
        UsageUpdate::Context {
            used: 30,
            capacity: 120,
        },
    );
    usage.apply(
        chat,
        Provider::Codex,
        UsageUpdate::Remaining {
            window_minutes: 300,
            percent: 60,
            resets_at: Some(5),
        },
    );
    assert_eq!(
        usage.summary(chat, Provider::Codex, 1).unwrap(),
        "Context 25% full   /   5h · 60% left"
    );
    assert_eq!(
        usage.summary(Uuid::nil(), Provider::Codex, 1).unwrap(),
        "5h · 60% left"
    );
    assert_eq!(usage.summary(chat, Provider::Claude, 1), None);
    usage.clear_context(chat);
    assert_eq!(usage.summary(chat, Provider::Codex, 5), None);
}
