//! Live chat of every channel in the list while it is live (or being
//! recorded): one follower per channel, all lines into one bounded buffer
//! for the CHAT pane. Followers start and stop as channels go live and
//! offline.

use std::{
    collections::{HashMap, HashSet, VecDeque},
    sync::{Arc, atomic::Ordering},
    time::Duration,
};

use chrono::{DateTime, Local};
use kickcapture_core::{
    kick::{
        KickResolver,
        chat::{ChatLine, follow_chat},
    },
    resolver::StreamResolver,
};
use tokio_util::sync::CancellationToken;

use super::{Engine, lock};

const MAX_LINES: usize = 3000;

#[derive(Debug, Clone)]
pub struct ChatMessage {
    pub at: DateTime<Local>,
    pub channel: String,
    pub user: String,
    pub text: String,
}

#[derive(Debug, Default)]
pub struct ChatState {
    pub lines: VecDeque<ChatMessage>,
    /// Channels whose chat is connected right now.
    pub connected: HashSet<String>,
    followers: HashMap<String, CancellationToken>,
    /// Messages ever received (to notice new ones).
    pub total: u64,
}

impl ChatState {
    pub fn following(&self) -> Vec<String> {
        let mut v: Vec<String> = self.followers.keys().cloned().collect();
        v.sort();
        v
    }
}

/// Keeps the set of followed chats in line with the channel list, every few
/// seconds.
pub fn start_manager(engine: &Arc<Engine>) {
    let e = Arc::clone(engine);
    engine.rt.spawn(async move {
        loop {
            sync(&e);
            tokio::select! {
                () = e.shutdown.cancelled() => return,
                () = tokio::time::sleep(Duration::from_secs(5)) => {}
            }
        }
    });
}

fn sync(e: &Arc<Engine>) {
    let enabled = e.chat_enabled.load(Ordering::Relaxed);
    let recording: HashSet<String> = lock(&e.slots).iter().filter(|s| s.state.is_active()).map(|s| s.channel.clone()).collect();
    let wanted: HashSet<String> = if enabled {
        lock(&e.channels).iter().filter(|c| c.status.is_live() || recording.contains(&c.name)).map(|c| c.name.clone()).collect()
    } else {
        HashSet::new()
    };
    let mut st = lock(&e.chat);
    // Stop chats no longer wanted.
    let gone: Vec<String> = st.followers.keys().filter(|c| !wanted.contains(*c)).cloned().collect();
    for c in gone {
        if let Some(t) = st.followers.remove(&c) {
            t.cancel();
        }
        st.connected.remove(&c);
    }
    // Start new ones.
    for c in wanted {
        if st.followers.contains_key(&c) {
            continue;
        }
        let cancel = e.shutdown.child_token();
        st.followers.insert(c.clone(), cancel.clone());
        spawn_follower(e, c, cancel);
    }
}

fn spawn_follower(e: &Arc<Engine>, channel: String, cancel: CancellationToken) {
    let resolver = KickResolver::new(e.http(), channel.clone());
    let Some(source) = resolver.chat_source() else { return };
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<ChatLine>();
    e.rt.spawn(follow_chat(e.http(), source, tx, cancel));
    let engine = Arc::downgrade(e);
    e.rt.spawn(async move {
        while let Some(line) = rx.recv().await {
            let Some(e) = engine.upgrade() else { return };
            {
                let mut st = lock(&e.chat);
                match line {
                    ChatLine::Msg { user, text, .. } => {
                        if st.lines.len() == MAX_LINES {
                            st.lines.pop_front();
                        }
                        st.lines.push_back(ChatMessage { at: Local::now(), channel: channel.clone(), user, text: readable(&text) });
                        st.total += 1;
                    }
                    ChatLine::Status { connected: true, .. } => {
                        st.connected.insert(channel.clone());
                    }
                    ChatLine::Status { connected: false, .. } => {
                        st.connected.remove(&channel);
                    }
                }
            }
            e.ctx().request_repaint_after(Duration::from_millis(150));
        }
    });
}

impl Engine {
    /// Turns following chats on or off (the CHAT pane's switch).
    pub fn set_chat_enabled(self: &Arc<Self>, on: bool) {
        self.chat_enabled.store(on, Ordering::Relaxed);
        sync(self);
    }

    pub fn clear_chat(&self) {
        lock(&self.chat).lines.clear();
    }
}

/// `[emote:123:KEKW]` -> `KEKW`; no control characters.
fn readable(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(i) = rest.find("[emote:") {
        out.push_str(&rest[..i]);
        let after = &rest[i + 7..];
        match after.find(']') {
            Some(j) => {
                let inner = &after[..j];
                out.push_str(inner.split_once(':').map_or(inner, |(_, n)| n));
                rest = &after[j + 1..];
            }
            None => {
                // Not an emote after all: keep the text as it was.
                rest = &rest[i..];
                break;
            }
        }
    }
    out.push_str(rest);
    out.chars().map(|c| if c.is_control() { ' ' } else { c }).collect()
}

#[cfg(test)]
mod tests {
    use super::readable;

    #[test]
    fn emotes_become_names() {
        assert_eq!(readable("lol [emote:37226:KEKW] [emote:1:LULW]\n"), "lol KEKW LULW ");
        assert_eq!(readable("[emote:broken"), "[emote:broken");
        assert_eq!(readable("plain"), "plain");
    }
}
