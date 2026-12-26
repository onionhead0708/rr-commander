// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! GNOME's previewer, a program of its own that Nautilus starts with the
//! space bar, over D-Bus (`org.gnome.NautilusPreviewer2`). A thread talks to
//! it: its first start can take seconds.

use std::{
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::Duration,
};

use ashpd::{
    WindowIdentifier,
    zbus::{
        self, Connection, MatchRule, Message, MessageStream, Proxy, message, proxy,
        zvariant::OwnedValue,
    },
};
use futures::{
    FutureExt as _, StreamExt as _,
    channel::mpsc::{UnboundedReceiver, UnboundedSender, unbounded},
};
use raw_window_handle::{RawDisplayHandle, RawWindowHandle};

use crate::preview::{Direction, Event};

const NAME: &str = "org.gnome.NautilusPreviewer";
const PATH: &str = "/org/gnome/NautilusPreviewer";
const INTERFACE: &str = "org.gnome.NautilusPreviewer2";
/// How long the end of the program waits for the window to close.
const CLOSING: Duration = Duration::from_millis(500);

enum Command {
    Show {
        uri: String,
        parent: String,
        /// Whether the previewer may be started for it.
        start: bool,
    },
    Close(mpsc::Sender<()>),
}

/// The preview window.
pub struct Preview {
    commands: UnboundedSender<Command>,
    showing: Arc<AtomicBool>,
    /// Our window as other programs name it. The name is good as long as
    /// this is kept.
    parent: Arc<Mutex<Option<WindowIdentifier>>>,
}

impl Preview {
    /// Shows nothing yet. What happens in the window goes to `events`.
    pub fn new(events: UnboundedSender<Event>) -> Self {
        let (commands, receiver) = unbounded();
        let showing = Arc::new(AtomicBool::new(false));
        let state = showing.clone();
        let started = std::thread::Builder::new()
            .name("preview".into())
            .spawn(move || futures::executor::block_on(talk(receiver, &events, &state)));
        if let Err(err) = started {
            tracing::warn!("preview: {err}");
        }
        Self {
            commands,
            showing,
            parent: Arc::default(),
        }
    }

    /// Keeps the preview above this window of ours. To be polled at once and
    /// on the main thread, while the window is there.
    pub fn attach(
        &self,
        window: RawWindowHandle,
        display: Option<RawDisplayHandle>,
    ) -> impl Future<Output = ()> + use<> {
        let parent = self.parent.clone();
        async move {
            let ours = WindowIdentifier::from_raw_handle(&window, display.as_ref()).await;
            if ours.is_none() {
                tracing::debug!("preview: the window cannot be its parent");
            }
            *parent.lock().unwrap_or_else(|e| e.into_inner()) = ours;
        }
    }

    /// Whether the window is open.
    pub fn is_showing(&self) -> bool {
        self.showing.load(Ordering::Relaxed)
    }

    /// Opens the window with the file at `path`, or shows it in the open one.
    pub fn show(&self, path: &Path) {
        self.send(path, true);
    }

    /// Shows the file at `path` if the window is still open.
    pub fn follow(&self, path: &Path) {
        self.send(path, false);
    }

    fn send(&self, path: &Path, start: bool) {
        let parent = self.parent.lock().unwrap_or_else(|e| e.into_inner());
        let _ = self.commands.unbounded_send(Command::Show {
            uri: crate::clipboard::file_uri(path),
            parent: parent.as_ref().map(ToString::to_string).unwrap_or_default(),
            start,
        });
    }

    /// Closes the window, if it is open. Waits for it a moment, so that it
    /// also goes when we end.
    pub fn close(&self) {
        if !self.is_showing() {
            return;
        }
        let (done, closed) = mpsc::channel();
        if self.commands.unbounded_send(Command::Close(done)).is_ok() {
            let _ = closed.recv_timeout(CLOSING);
        }
    }
}

/// Carries out the commands and passes on what the previewer says.
async fn talk(
    mut commands: UnboundedReceiver<Command>,
    events: &UnboundedSender<Event>,
    showing: &AtomicBool,
) {
    let mut open = None;
    loop {
        // No connection before the first command.
        let command = match &mut open {
            None => commands.next().await,
            Some((_, signals)) => {
                let signals: &mut MessageStream = signals;
                futures::select_biased! {
                    message = signals.next().fuse() => {
                        match message {
                            Some(Ok(message)) => heard(&message, events, showing),
                            Some(Err(err)) => tracing::debug!("preview: {err}"),
                            // The bus is gone; the next command tries again.
                            None => {
                                showing.store(false, Ordering::Relaxed);
                                open = None;
                            }
                        }
                        continue;
                    }
                    command = commands.next() => command,
                }
            }
        };
        let Some(command) = command else { return };
        if open.is_none() {
            match connect().await {
                Ok(made) => open = Some(made),
                Err(err) => {
                    let _ = events.unbounded_send(Event::Failed(err.to_string()));
                    continue;
                }
            }
        }
        let Some((connection, _)) = &open else {
            continue;
        };
        match command {
            Command::Show { uri, parent, start } => {
                match show(connection, &uri, &parent, start).await {
                    Ok(()) => showing.store(true, Ordering::Relaxed),
                    Err(err) => {
                        showing.store(false, Ordering::Relaxed);
                        tracing::debug!("preview: {err}");
                        if start {
                            let _ = events.unbounded_send(trouble(&err));
                        }
                    }
                }
            }
            Command::Close(done) => {
                let closed = connection
                    .call_method(Some(NAME), PATH, Some(INTERFACE), "Close", &())
                    .await;
                if let Err(err) = closed {
                    tracing::debug!("preview: {err}");
                }
                showing.store(false, Ordering::Relaxed);
                let _ = done.send(());
            }
        }
    }
}

async fn connect() -> zbus::Result<(Connection, MessageStream)> {
    let connection = Connection::session().await?;
    let rule = MatchRule::builder()
        .msg_type(message::Type::Signal)
        .path(PATH)?
        .build();
    let signals = MessageStream::for_match_rule(rule, &connection, None).await?;
    Ok((connection, signals))
}

async fn show(connection: &Connection, uri: &str, parent: &str, start: bool) -> zbus::Result<()> {
    let previewer: Proxy = proxy::Builder::new(connection)
        .destination(NAME)?
        .path(PATH)?
        .interface(INTERFACE)?
        .cache_properties(proxy::CacheProperties::No)
        .build()
        .await?;
    let flags = if start {
        Default::default()
    } else {
        proxy::MethodFlags::NoAutoStart.into()
    };
    // Not "close if it shows this file already": we know that ourselves.
    let request = (uri, parent, false, "");
    previewer
        .call_with_flags::<_, _, ()>("ShowFile", flags, &request)
        .await
        .map(|_| ())
}

fn trouble(err: &zbus::Error) -> Event {
    match err {
        zbus::Error::MethodError(name, ..)
            if name.as_str() == "org.freedesktop.DBus.Error.ServiceUnknown" =>
        {
            Event::Missing
        }
        err => Event::Failed(err.to_string()),
    }
}

/// A signal of the previewer.
fn heard(message: &Message, events: &UnboundedSender<Event>, showing: &AtomicBool) {
    let header = message.header();
    match header.member().map(|member| member.as_str()) {
        Some("SelectionEvent") => {
            let direction = message.body().deserialize::<u32>().ok().and_then(direction);
            if let Some(direction) = direction {
                let _ = events.unbounded_send(Event::Step(direction));
            }
        }
        Some("PropertiesChanged") => {
            type Changed = (
                String,
                std::collections::HashMap<String, OwnedValue>,
                Vec<String>,
            );
            if let Ok((_, changed, _)) = message.body().deserialize::<Changed>()
                && let Some(visible) = changed.get("Visible")
                && let Ok(visible) = bool::try_from(visible)
            {
                showing.store(visible, Ordering::Relaxed);
            }
        }
        _ => {}
    }
}

/// `GtkDirectionType`.
fn direction(number: u32) -> Option<Direction> {
    match number {
        2 => Some(Direction::Up),
        3 => Some(Direction::Down),
        4 => Some(Direction::Left),
        5 => Some(Direction::Right),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    macro_rules! signal {
        ($member:expr, $body:expr) => {
            Message::signal(PATH, INTERFACE, $member)
                .unwrap()
                .build($body)
                .unwrap()
        };
    }

    #[test]
    fn hears_arrow_keys_and_the_window_closing() {
        let (sender, mut events) = unbounded();
        let showing = AtomicBool::new(true);
        for number in [2u32, 5, 0] {
            heard(&signal!("SelectionEvent", &number), &sender, &showing);
        }
        assert_eq!(events.try_recv().ok(), Some(Event::Step(Direction::Up)));
        assert_eq!(events.try_recv().ok(), Some(Event::Step(Direction::Right)));
        assert!(events.try_recv().is_err());

        let changed = |name: &str, value: zbus::zvariant::Value<'static>| {
            let changed = std::collections::HashMap::from([(name.to_owned(), value)]);
            signal!(
                "PropertiesChanged",
                &(INTERFACE, changed, Vec::<String>::new())
            )
        };
        heard(&changed("ParentHandle", "x11:1".into()), &sender, &showing);
        assert!(showing.load(Ordering::Relaxed));
        heard(&changed("Visible", false.into()), &sender, &showing);
        assert!(!showing.load(Ordering::Relaxed));
        assert!(events.try_recv().is_err());
    }
}
