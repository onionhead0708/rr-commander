// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! "Connect to server" (`cm_NetworkConnect`): the saved servers and their
//! options (upstream: the FTP plugin's connection list and dialog,
//! `doublecmd/plugins/wfx/ftp/src/FtpConfDlg.pas`). Works on a copy, saved
//! with Save or Connect. Passwords are asked when connecting.

use dc_config::network::Site;
use dc_vfs_net::{Protocol, Proxy, Server};
use gpui::{
    AppContext as _, BorrowAppContext as _, ClickEvent, Context, Entity, FocusHandle, KeyDownEvent,
    Render, SharedString, Subscription, UniformListScrollHandle, WeakEntity, Window, div,
    prelude::*, px, size, uniform_list,
};
use gpui_component::{
    ActiveTheme as _, IndexPath, Root, TitleBar,
    checkbox::Checkbox,
    input::{Input, InputEvent, InputState},
    select::{Select, SelectEvent, SelectState},
};

use crate::{
    buttons::{ButtonIcon, ButtonRow, icon_button},
    config::Config,
    dialog::button,
    i18n::{tr, trf},
    workspace::Workspace,
};

/// In the order of [`Protocol::ALL`].
const PROTOCOLS: [&str; 6] = [
    "SFTP (SSH)",
    "SCP (SSH without SFTP)",
    "FTP, not encrypted",
    "FTP with TLS (explicit)",
    "FTPS (implicit TLS)",
    "Windows share (SMB)",
];

impl Workspace {
    /// `cm_NetworkConnect`: opens the window (or raises it).
    pub(crate) fn open_network_window(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(handle) = self.network_window
            && handle
                .update(cx, |_, window, _| window.activate_window())
                .is_ok()
        {
            return;
        }
        let workspace = cx.entity().downgrade();
        let main_window = window.window_handle();
        let sites = Config::get(cx).settings.network.sites.clone();
        let bounds = gpui::Bounds::centered(None, size(px(860.0), px(560.0)), cx);
        let opened = cx.open_window(
            crate::chrome::window_options(bounds, size(px(680.0), px(440.0))),
            |window, cx| {
                window.set_window_title(tr("Connect to server — RR Commander"));
                let view =
                    cx.new(|cx| NetworkWindow::new(workspace, main_window, sites, window, cx));
                view.update(cx, |this, cx| {
                    if this.sites.is_empty() {
                        this.add(window, cx);
                        this.changed = false;
                    } else {
                        this.select(Some(0), window, cx);
                        window.focus(&this.focus, cx);
                    }
                });
                cx.new(|cx| Root::new(view, window, cx))
            },
        );
        match opened {
            Ok(handle) => self.network_window = Some(handle.into()),
            Err(err) => tracing::error!("cannot open the Connect to server window: {err:#}"),
        }
    }
}

/// The text fields, in the order of the form.
struct Fields {
    name: Entity<InputState>,
    host: Entity<InputState>,
    port: Entity<InputState>,
    user: Entity<InputState>,
    path: Entity<InputState>,
    private_key: Entity<InputState>,
    encoding: Entity<InputState>,
    init_commands: Entity<InputState>,
    proxy: Entity<InputState>,
}

impl Fields {
    fn all(&self) -> [&Entity<InputState>; 9] {
        [
            &self.name,
            &self.host,
            &self.port,
            &self.user,
            &self.path,
            &self.private_key,
            &self.encoding,
            &self.init_commands,
            &self.proxy,
        ]
    }
}

/// The window.
pub struct NetworkWindow {
    focus: FocusHandle,
    workspace: WeakEntity<Workspace>,
    main_window: gpui::AnyWindowHandle,
    sites: Vec<Site>,
    selected: Option<usize>,
    protocol: Entity<SelectState<Vec<SharedString>>>,
    fields: Fields,
    /// The fields are being filled in, not typed in.
    loading: bool,
    changed: bool,
    status: Option<String>,
    scroll: UniformListScrollHandle,
    _subscriptions: Vec<Subscription>,
}

/// The parts of a site's URL as the form shows them: protocol, host, port,
/// user, path.
fn split_url(url: &str) -> (Protocol, [String; 4]) {
    let Some((server, path)) = Server::parse_url(url) else {
        return Default::default();
    };
    let port = if server.port == server.protocol.default_port() {
        String::new()
    } else {
        server.port.to_string()
    };
    let path = path
        .map(|p| dc_core::slashes(&p).into_owned())
        .unwrap_or_default();
    (server.protocol, [server.host, port, server.user, path])
}

/// The URL for the form's parts, or what is wrong with them.
fn join_url(
    protocol: Protocol,
    host: &str,
    port: &str,
    user: &str,
    path: &str,
) -> Result<String, &'static str> {
    let (host, port, path) = (host.trim(), port.trim(), path.trim());
    if host.is_empty() {
        return Err(tr("Enter the host name"));
    }
    let port = match port {
        "" => 0,
        port => port
            .parse()
            .ok()
            .filter(|p| *p != 0)
            .ok_or(tr("The port is a number from 1 to 65535"))?,
    };
    let host = host.trim_start_matches('[').trim_end_matches(']');
    let mut url = Server::new(protocol, host, port, user.trim()).to_string();
    if !path.is_empty() {
        if !path.starts_with('/') {
            url.push('/');
        }
        url.push_str(path);
    }
    match Server::parse_url(&url) {
        Some((server, _)) if server.protocol == protocol => Ok(url),
        _ => Err(tr("This is not a valid host name")),
    }
}

impl NetworkWindow {
    fn new(
        workspace: WeakEntity<Workspace>,
        main_window: gpui::AnyWindowHandle,
        sites: Vec<Site>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut subscriptions = Vec::new();
        let mut field = |hint: &'static str, cx: &mut Context<Self>| {
            let state = cx.new(|cx| InputState::new(window, cx).placeholder(hint));
            subscriptions.push(cx.subscribe_in(
                &state,
                window,
                |this: &mut Self, _, event: &InputEvent, window, cx| match event {
                    InputEvent::Change => this.store_fields(cx),
                    InputEvent::PressEnter { .. } => this.connect(window, cx),
                    _ => {}
                },
            ));
            state
        };
        let fields = Fields {
            name: field("as shown in the list", cx),
            host: field("example.org", cx),
            port: field("default", cx),
            user: field("", cx),
            path: field("the login folder", cx),
            private_key: field("~/.ssh/id_*", cx),
            encoding: field("utf-8", cx),
            init_commands: field("separated by ;", cx),
            proxy: field("socks5://user@host:1080", cx),
        };
        let names: Vec<SharedString> = PROTOCOLS.iter().map(|p| SharedString::from(*p)).collect();
        let protocol = cx.new(|cx| SelectState::new(names, Some(IndexPath::new(0)), window, cx));
        subscriptions.push(cx.subscribe(
            &protocol,
            |this: &mut Self, _, _: &SelectEvent<Vec<SharedString>>, cx| this.store_fields(cx),
        ));
        Self {
            focus: cx.focus_handle(),
            workspace,
            main_window,
            sites,
            selected: None,
            protocol,
            fields,
            loading: false,
            changed: false,
            status: None,
            scroll: UniformListScrollHandle::new(),
            _subscriptions: subscriptions,
        }
    }

    fn site(&self) -> Option<&Site> {
        self.sites.get(self.selected?)
    }

    fn chosen_protocol(&self, cx: &gpui::App) -> Protocol {
        self.protocol
            .read(cx)
            .selected_index(cx)
            .and_then(|i| Protocol::ALL.get(i.row).copied())
            .unwrap_or_default()
    }

    fn select(&mut self, index: Option<usize>, window: &mut Window, cx: &mut Context<Self>) {
        self.selected = index.filter(|i| *i < self.sites.len());
        let site = self.site().cloned().unwrap_or_default();
        let (protocol, [host, port, user, path]) = split_url(&site.url);
        let texts = [
            site.name,
            host,
            port,
            user,
            path,
            site.private_key,
            site.encoding,
            site.init_commands.join("; "),
            site.proxy,
        ];
        self.loading = true;
        for (field, text) in self.fields.all().into_iter().zip(texts) {
            field.update(cx, |input, cx| input.set_value(text, window, cx));
        }
        let row = Protocol::ALL.iter().position(|p| *p == protocol);
        self.protocol.update(cx, |s, cx| {
            s.set_selected_index(row.map(IndexPath::new), window, cx)
        });
        self.loading = false;
        self.status = None;
        if let Some(index) = self.selected {
            self.scroll
                .scroll_to_item(index, gpui::ScrollStrategy::Nearest);
        }
        cx.notify();
    }

    fn store_fields(&mut self, cx: &mut Context<Self>) {
        if self.loading {
            return;
        }
        let protocol = self.chosen_protocol(cx);
        let [name, host, port, user, path, key, encoding, commands, proxy] = self
            .fields
            .all()
            .map(|field| field.read(cx).value().to_string());
        let url = join_url(protocol, &host, &port, &user, &path);
        let proxy = proxy.trim();
        let bad_proxy = !proxy.is_empty() && Proxy::parse_url(proxy).is_none();
        let Some(site) = self.selected.and_then(|i| self.sites.get_mut(i)) else {
            return;
        };
        let before = site.clone();
        site.name = name.trim().to_owned();
        site.proxy = proxy.to_owned();
        site.private_key = key.trim().to_owned();
        site.encoding = encoding.trim().to_owned();
        site.init_commands = commands
            .split(';')
            .map(str::trim)
            .filter(|c| !c.is_empty())
            .map(str::to_owned)
            .collect();
        self.status = match url {
            Ok(url) => {
                site.url = url;
                bad_proxy.then(|| {
                    tr("Proxy: socks5://, socks4:// or http://, then user@host:port, without a password")
                        .into()
                })
            }
            Err(message) => {
                site.url.clear();
                Some(message.into())
            }
        };
        self.changed |= *site != before;
        cx.notify();
    }

    fn toggle(&mut self, which: fn(&mut Site) -> &mut bool, cx: &mut Context<Self>) {
        if let Some(site) = self.selected.and_then(|i| self.sites.get_mut(i)) {
            let flag = which(site);
            *flag = !*flag;
            self.changed = true;
            cx.notify();
        }
    }

    fn insert(&mut self, site: Site, window: &mut Window, cx: &mut Context<Self>) {
        let at = self.selected.map_or(self.sites.len(), |i| i + 1);
        self.sites.insert(at, site);
        self.changed = true;
        self.select(Some(at), window, cx);
        // The host is what a new entry needs first.
        self.fields
            .host
            .update(cx, |input, cx| input.focus(window, cx));
    }

    fn add(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.insert(Site::default(), window, cx);
    }

    fn duplicate(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(mut site) = self.site().cloned() {
            site.name = format!("{} (copy)", title(&site));
            self.insert(site, window, cx);
        }
    }

    fn delete(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(index) = self.selected {
            self.sites.remove(index);
            self.changed = true;
            let next = index.min(self.sites.len().saturating_sub(1));
            self.select(Some(next), window, cx);
        }
    }

    fn move_selected(&mut self, up: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(index) = self.selected else {
            return;
        };
        let to = if up {
            index.checked_sub(1)
        } else {
            Some(index + 1).filter(|to| *to < self.sites.len())
        };
        if let Some(to) = to {
            self.sites.swap(index, to);
            self.changed = true;
            self.select(Some(to), window, cx);
        }
    }

    /// Whether it worked; `status` says why not.
    fn save(&mut self, cx: &mut Context<Self>) -> bool {
        self.store_fields(cx);
        // Entries never filled in go.
        let sites: Vec<Site> = self
            .sites
            .iter()
            .filter(|site| !site.url.is_empty())
            .cloned()
            .map(|mut site| {
                site.name = title(&site);
                site
            })
            .collect();
        let saved = cx.update_global::<Config, _>(|config, _| {
            config.settings.network.sites = sites;
            config.save()
        });
        crate::network::apply_settings(cx);
        match saved {
            Ok(()) => {
                self.changed = false;
                true
            }
            Err(err) => {
                self.status = Some(trf!("Not saved: {err}", err));
                cx.notify();
                false
            }
        }
    }

    /// Saves, and goes there in the main window's active panel.
    fn connect(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.store_fields(cx);
        let Some(site) = self.site().cloned() else {
            return;
        };
        if site.url.is_empty() {
            self.status
                .get_or_insert_with(|| tr("Enter the host name").into());
            return cx.notify();
        }
        if self.changed && !self.save(cx) {
            return;
        }
        let workspace = self.workspace.clone();
        self.main_window
            .update(cx, |_, window, cx| {
                workspace
                    .update(cx, |ws, cx| ws.connect_site(&site, cx))
                    .ok();
                window.activate_window();
            })
            .ok();
        window.remove_window();
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let ks = &event.keystroke;
        let in_list = self.focus.is_focused(window);
        match (ks.key.as_str(), ks.modifiers.control, ks.modifiers.alt) {
            ("escape", _, _) => window.remove_window(),
            ("s", true, _) => {
                if self.save(cx) {
                    window.remove_window();
                }
            }
            ("up", false, true) => self.move_selected(true, window, cx),
            ("down", false, true) => self.move_selected(false, window, cx),
            ("up", false, false) if in_list => {
                let index = self.selected.map_or(0, |i| i.saturating_sub(1));
                self.select(Some(index), window, cx);
            }
            ("down", false, false) if in_list => {
                let last = self.sites.len().saturating_sub(1);
                let index = self.selected.map_or(0, |i| (i + 1).min(last));
                self.select(Some(index), window, cx);
            }
            ("insert", false, false) if in_list => self.add(window, cx),
            ("delete", false, false) if in_list => self.delete(window, cx),
            ("enter", false, false) if in_list => self.connect(window, cx),
            _ => return,
        }
        cx.stop_propagation();
    }
}

/// The name, or the address of a site without one.
fn title(site: &Site) -> String {
    if !site.name.is_empty() {
        return site.name.clone();
    }
    match Server::parse_url(&site.url) {
        Some((server, _)) => server.host_port(),
        None => tr("New server").into(),
    }
}

impl Render for NetworkWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let row = || div().flex().flex_row().items_center().gap_2();
        let label = |text: &'static str| {
            div()
                .w(px(110.0))
                .flex_none()
                .text_color(theme.muted_foreground)
                .child(text)
        };
        let line = |text: &'static str, input: &Entity<InputState>| {
            row()
                .child(label(text))
                .child(div().flex_1().child(Input::new(input)))
        };
        let list = uniform_list(
            "sites",
            self.sites.len(),
            cx.processor(|this, range: std::ops::Range<usize>, _, cx| {
                let theme = cx.theme();
                range
                    .filter_map(|index| {
                        let site = this.sites.get(index)?;
                        let current = this.selected == Some(index);
                        Some(
                            div()
                                .id(index)
                                .h(px(22.0))
                                .w_full()
                                .px_2()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap_3()
                                .cursor_pointer()
                                .when(current, |r| {
                                    r.bg(theme.list_active)
                                        .border_1()
                                        .border_color(theme.list_active_border)
                                })
                                .when(!current, |r| r.hover(|r| r.bg(theme.list_hover)))
                                .child(
                                    div()
                                        .w(px(130.0))
                                        .flex_none()
                                        .overflow_hidden()
                                        .whitespace_nowrap()
                                        .text_ellipsis()
                                        .child(title(site)),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .overflow_hidden()
                                        .whitespace_nowrap()
                                        .text_ellipsis()
                                        .text_color(theme.muted_foreground)
                                        .child(site.url.clone()),
                                )
                                .on_click(cx.listener(
                                    move |this, event: &ClickEvent, window, cx| {
                                        this.select(Some(index), window, cx);
                                        window.focus(&this.focus, cx);
                                        if event.click_count() == 2 {
                                            this.connect(window, cx);
                                        }
                                    },
                                )),
                        )
                    })
                    .collect()
            }),
        )
        .track_scroll(&self.scroll)
        .flex_1();

        let check = |id: &'static str,
                     text: &'static str,
                     checked: bool,
                     which: fn(&mut Site) -> &mut bool| {
            Checkbox::new(id)
                .label(text)
                .checked(checked)
                .on_click(cx.listener(move |this, _: &bool, _, cx| this.toggle(which, cx)))
        };
        let mut form = div().flex().flex_col().gap_2();
        if let Some(site) = self.site() {
            let f = &self.fields;
            form = form
                .child(
                    row()
                        .child(label(tr("Protocol")))
                        .child(div().w(px(220.0)).child(Select::new(&self.protocol))),
                )
                .child(
                    line(tr("Host"), &f.host)
                        .child(div().text_color(theme.muted_foreground).child(tr("Port")))
                        .child(div().w(px(90.0)).child(Input::new(&f.port))),
                )
                .child(line(tr("User"), &f.user))
                .child(line(tr("Folder"), &f.path))
                .child(line(tr("Name"), &f.name));
            form = if self.chosen_protocol(cx).is_ssh() {
                form.child(line(tr("Private key"), &f.private_key))
                    .child(check(
                        "agent",
                        tr("Use the keys of the SSH agent"),
                        site.use_agent,
                        |s| &mut s.use_agent,
                    ))
            } else if self.chosen_protocol(cx).is_ftp() {
                form.child(line(tr("Character set"), &f.encoding))
                    .child(line(tr("After login"), &f.init_commands))
                    .child(
                        row()
                            .gap_4()
                            .child(check("passive", tr("Passive mode"), site.passive, |s| {
                                &mut s.passive
                            }))
                            .child(check(
                                "hidden",
                                tr("Ask for hidden files"),
                                site.show_hidden,
                                |s| &mut s.show_hidden,
                            )),
                    )
            } else {
                form.child(div().text_color(theme.muted_foreground).child(tr(
                    "The folder starts with the share; without one all shares are listed. \
                             User: name, DOMAIN;name or guest.",
                )))
            };
            // Refused for shares, so nobody should have to search for it.
            if self.chosen_protocol(cx) != Protocol::Smb || !site.proxy.is_empty() {
                form = form.child(line(tr("Proxy"), &f.proxy));
            }
        } else {
            form = form.child(
                div()
                    .text_color(theme.muted_foreground)
                    .child(tr("No servers yet.")),
            );
        }

        let tool =
            |id: &'static str, text: &'static str| button(&theme, id.into(), text.into(), false);
        let tools =
            div()
                .flex()
                .flex_row()
                .flex_wrap()
                .gap_2()
                .child(
                    tool("add", tr("New (Ins)")).on_click(
                        cx.listener(|this, _: &ClickEvent, window, cx| this.add(window, cx)),
                    ),
                )
                .child(tool("duplicate", tr("Duplicate")).on_click(
                    cx.listener(|this, _: &ClickEvent, window, cx| this.duplicate(window, cx)),
                ))
                .child(tool("delete", tr("Delete")).on_click(
                    cx.listener(|this, _: &ClickEvent, window, cx| this.delete(window, cx)),
                ))
                .child(tool("up", tr("Move up (Alt+↑)")).on_click(cx.listener(
                    |this, _: &ClickEvent, window, cx| this.move_selected(true, window, cx),
                )))
                .child(tool("down", tr("Move down (Alt+↓)")).on_click(cx.listener(
                    |this, _: &ClickEvent, window, cx| this.move_selected(false, window, cx),
                )));
        let status = self
            .status
            .clone()
            .unwrap_or_else(|| tr("The password is asked when connecting.").into());

        div()
            .id("network-window")
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::on_key_down))
            .size_full()
            .flex()
            .flex_col()
            .bg(theme.background)
            .text_color(theme.foreground)
            .text_size(px(13.0))
            .when(crate::chrome::own_title_bar(window), |this| {
                this.child(
                    TitleBar::new()
                        .child(div().flex_1().text_center().child(tr("Connect to server"))),
                )
            })
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .p_3()
                    .gap_3()
                    .flex()
                    .flex_row()
                    .child(
                        div()
                            .w_1_2()
                            .flex()
                            .flex_col()
                            .border_1()
                            .border_color(theme.border)
                            .bg(theme.colors.list)
                            .child(list),
                    )
                    .child(
                        div()
                            .w_1_2()
                            .flex()
                            .flex_col()
                            .gap_3()
                            .child(form)
                            .child(tools),
                    ),
            )
            .child(
                row()
                    .p_3()
                    .child(
                        div()
                            .flex_1()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .text_color(if self.status.is_some() {
                                theme.danger
                            } else {
                                theme.muted_foreground
                            })
                            .child(status),
                    )
                    .child(
                        ButtonRow::new()
                            .accept(
                                icon_button(
                                    &theme,
                                    "connect",
                                    ButtonIcon::Connect,
                                    tr("Connect"),
                                    true,
                                )
                                .on_click(cx.listener(
                                    |this, _: &ClickEvent, window, cx| this.connect(window, cx),
                                )),
                            )
                            .other(
                                icon_button(&theme, "save", ButtonIcon::Save, tr("Save"), false)
                                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                        if this.save(cx) {
                                            window.remove_window();
                                        }
                                    })),
                            )
                            .cancel(
                                icon_button(
                                    &theme,
                                    "cancel",
                                    ButtonIcon::Cross,
                                    tr("Cancel"),
                                    false,
                                )
                                .on_click(cx.listener(
                                    |_, _: &ClickEvent, window, _| window.remove_window(),
                                )),
                            ),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn form_and_url() {
        let url = join_url(Protocol::Sftp, " h.example ", "2222", "a@b", "srv/x y").unwrap();
        assert_eq!(url, "sftp://a%40b@h.example:2222/srv/x y");
        let (protocol, parts) = split_url(&url);
        assert_eq!(protocol, Protocol::Sftp);
        assert_eq!(parts, ["h.example", "2222", "a@b", "/srv/x y"]);
        let url = join_url(Protocol::FtpsImplicit, "::1", "", "me", "").unwrap();
        assert_eq!(split_url(&url).1, ["::1", "", "me", ""]);
        assert!(join_url(Protocol::Ftp, "", "", "", "").is_err());
        assert!(join_url(Protocol::Ftp, "h", "0", "", "").is_err());
        assert!(join_url(Protocol::Ftp, "a b/c", "", "", "").is_err());
    }
}
