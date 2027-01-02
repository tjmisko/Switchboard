//! `switchboard bar --follow`: one line per change to `live.json`.

use crate::{
    bar::Bar,
    present::{
        self, Feed,
        subscribe::{Change, Subscription},
        watch,
    },
    process,
};
use std::{io, path::Path, time::Duration};

// Ends when the cells change by themselves, with no new feed.
async fn settles(feed: &Feed) {
    let now = chrono::Utc::now().timestamp_millis();
    match present::next_change(feed, now) {
        Some(at) => {
            let wait = u64::try_from(at - now).unwrap_or(0);
            tokio::time::sleep(Duration::from_millis(wait)).await;
        }
        None => std::future::pending().await,
    }
}

pub async fn run(
    path: &Path,
    bar: Bar,
    read: impl Fn(&Path) -> io::Result<Feed>,
    mut emit: impl FnMut(&str) -> io::Result<()>,
) -> io::Result<()> {
    if let Some(dir) = path.parent() {
        crate::config::create_private_dirs(dir)?;
    }
    let mut changes = Subscription::new(path);
    let mut change = Some(changes.next().await?);
    let mut publisher = None;
    let mut shown = None;
    let mut latest = Feed::default();
    loop {
        let feed = match change {
            Some(Change::Line(line)) => Some(present::parse(&line)),
            Some(Change::File) => Some(read(path)),
            None => None,
        };
        // Half-written; the next change brings the rest.
        let partial =
            matches!(&feed, Some(Err(error)) if error.kind() == io::ErrorKind::InvalidData);
        if !partial {
            if let Some(feed) = feed {
                latest = feed.unwrap_or_default();
                publisher = present::live_owner(&latest).and_then(process::open_watch);
            }
            let next = bar.show(&latest, publisher.is_some());
            if shown.as_ref() != Some(&next) {
                emit(&next)?;
                shown = Some(next);
            }
        }
        change = tokio::select! {
            change = changes.next() => Some(change?),
            _ = watch::exited(publisher.as_ref()) => Some(Change::File),
            () = settles(&latest) => None,
        };
    }
}
