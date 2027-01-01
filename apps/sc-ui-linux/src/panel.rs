mod card;
mod keyboard;
use card::Card;
use gtk::{
    Orientation::{Horizontal, Vertical},
    gdk, glib,
    prelude::*,
};
use sc_ui_core::{
    Activation, HistoryKind, ItemId, Rows, SelectionSet, UiAction as Action, UiPatch as Patch,
    desktop::{Command, Desktop, Element, FILTERS, PURGE_WARNING, Page, filter},
    desktop::{Connection, Notice, empty, status},
};
use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    path::PathBuf,
    rc::{Rc, Weak},
    time::Duration,
};

struct View {
    desktop: RefCell<Desktop>,
    window: gtk::ApplicationWindow,
    status: gtk::Label,
    banner: gtk::Button,
    history: gtk::Box,
    search: gtk::SearchEntry,
    composing: Cell<bool>,
    form: gtk::ScrolledWindow,
    scroller: gtk::ScrolledWindow,
    css: gtk::CssProvider,
    grid: Cell<bool>,
    filter: Cell<usize>,
    zoom: Cell<i32>,
    rows: RefCell<Rows>,
    images: RefCell<HashMap<ItemId, PathBuf>>,
    model: gtk::StringList,
    selection: gtk::SingleSelection,
    checked: RefCell<SelectionSet>,
    count: gtk::Label,
    cards: RefCell<HashMap<usize, Card>>,
    alt: Cell<bool>,
    batch_bar: gtk::Revealer,
    toast: gtk::Revealer,
    feedback: gtk::Label,
    dot: gtk::Label,
    summary: gtk::Label,
    hint: gtk::Label,
    nav: RefCell<Vec<(Page, gtk::Button)>>,
    stack: gtk::Stack,
    empty_title: gtk::Label,
    empty_hint: gtk::Label,
    fields: RefCell<Vec<(usize, gtk::Box)>>,
    confirming: Cell<bool>,
}

fn note(text: &str) -> gtk::Label {
    gtk::Label::builder()
        .label(text)
        .wrap(true)
        .wrap_mode(gtk::pango::WrapMode::WordChar)
        .xalign(0.0)
        .build()
}

impl View {
    fn send(&self, action: Action) {
        let error = self
            .desktop
            .borrow()
            .session
            .as_ref()
            .and_then(|s| s.send(action).err());
        if let Some(error) = error {
            self.desktop
                .borrow_mut()
                .notify(Notice::Error, error.to_string());
        }
    }
    fn selected(&self) -> Option<ItemId> {
        self.rows
            .borrow()
            .items
            .get(self.selection.selected() as usize)
            .map(|row| row.item_id)
    }
    fn activate(&self, plain_text_only: bool) {
        if let Some(item_id) = self.selected() {
            if WidgetExt::display(&self.window)
                .type_()
                .name()
                .contains("Wayland")
                || matches!(
                    self.desktop.borrow().screen.runtime.clipboard.as_str(),
                    "ext-data-control" | "wlr-data-control"
                )
            {
                self.send(Action::Activate {
                    item_id,
                    plain_text_only,
                });
            } else {
                self.send(Action::CloseRequested {
                    handoff_paste: Some(Activation {
                        item_id,
                        plain_text_only,
                    }),
                });
            }
        }
    }

    fn count(&self) {
        self.batch_bar
            .set_reveal_child(!self.checked.borrow().is_empty());
        self.count
            .set_text(&format!("已选 {}", self.checked.borrow().len()));
    }
    fn deselect(&self) {
        self.checked.borrow_mut().clear();
        self.count();
        let n = self.model.n_items();
        if n != 0 {
            self.model.items_changed(0, n, n);
        }
    }
    fn clear(&self) {
        self.keycaps(false);
        self.images.borrow_mut().clear();
        self.model.splice(0, self.model.n_items(), &[]);
        *self.rows.borrow_mut() = Rows::default();
        self.deselect();
    }

    fn refresh(&self, patch: Patch) {
        let reset = matches!(patch, Patch::ResetSnapshot { .. });
        let selected = self.selected();
        if !self
            .desktop
            .borrow()
            .session
            .as_ref()
            .is_some_and(|s| self.rows.borrow_mut().apply(patch, s))
        {
            return;
        }
        if reset {
            self.images.borrow_mut().clear();
        }
        let (title, hint) = empty(!self.search.text().is_empty() || self.filter.get() != 0);
        self.empty_title.set_text(title);
        self.empty_hint.set_text(hint);
        self.stack
            .set_visible_child_name(if self.rows.borrow().items.is_empty() {
                "empty"
            } else {
                "list"
            });
        let first = if reset { 0 } else { self.model.n_items() };
        let placeholders = vec![""; self.rows.borrow().items.len() - first as usize];
        self.model
            .splice(first, self.model.n_items() - first, &placeholders);
        if reset
            && let Some(index) = self
                .rows
                .borrow()
                .items
                .iter()
                .position(|r| Some(r.item_id) == selected)
        {
            self.selection.set_selected(index as u32);
        }
    }

    fn list(self: &Rc<Self>) {
        let grid = self.grid.get();
        let size = self.zoom.get() * if grid { 112 } else { 64 } / 100;
        let factory = gtk::SignalListItemFactory::new();
        let weak = Rc::downgrade(self);
        factory.connect_setup(move |_, object| {
            let item = object.downcast_ref::<gtk::ListItem>().expect("list item");
            if let Some(view) = weak.upgrade() {
                let card = Card::new(item, &view, grid, size);
                view.cards.borrow_mut().insert(item.as_ptr() as usize, card);
            }
        });
        let weak = Rc::downgrade(self);
        factory.connect_bind(move |_, object| {
            if let Some(view) = weak.upgrade()
                && let Some(card) = view.cards.borrow().get(&(object.as_ptr() as usize))
                && let Some(item) = card.item.upgrade()
            {
                card.bind(&view, item.position() as usize);
            }
        });
        let weak = Rc::downgrade(self);
        factory.connect_unbind(move |_, object| {
            if let Some(view) = weak.upgrade()
                && let Some(card) = view.cards.borrow().get(&(object.as_ptr() as usize))
            {
                card.image.clear();
                card.actions.set_visible(false);
                card.keys.set_visible(false);
                card.badge.set_opacity(1.);
            }
        });
        let weak = Rc::downgrade(self);
        factory.connect_teardown(move |_, object| {
            if let Some(view) = weak.upgrade() {
                view.cards.borrow_mut().remove(&(object.as_ptr() as usize));
            }
        });
        let weak = Rc::downgrade(self);
        let activate = move |index| {
            if let Some(view) = weak.upgrade() {
                view.selection.set_selected(index);
                view.activate(false);
            }
        };
        if grid {
            let list = gtk::GridView::new(Some(self.selection.clone()), Some(factory));
            list.set_min_columns(2);
            list.set_max_columns(8);
            list.connect_activate(move |_, index| activate(index));
            self.scroller.set_child(Some(&list));
        } else {
            let list = gtk::ListView::new(Some(self.selection.clone()), Some(factory));
            list.connect_activate(move |_, index| activate(index));
            self.scroller.set_child(Some(&list));
        }
    }

    fn confirm(self: &Rc<Self>, message: &str, action: impl Fn(&Rc<Self>) + 'static) {
        let dialog = gtk::MessageDialog::builder()
            .transient_for(&self.window)
            .modal(true)
            .message_type(gtk::MessageType::Warning)
            .buttons(gtk::ButtonsType::OkCancel)
            .text(message)
            .build();
        self.confirming.set(true);
        let view = self.clone();
        dialog.connect_response(move |dialog, reply| {
            dialog.close();
            view.confirming.set(false);
            if reply == gtk::ResponseType::Ok {
                action(&view);
            }
        });
        dialog.present();
    }
    fn run(self: &Rc<Self>, command: Command) {
        if self.desktop.borrow().busy() {
            return;
        }
        let confirm = self.desktop.borrow().screen.confirmation(command);
        let apply = move |v: &Rc<Self>| {
            let render = v.desktop.borrow_mut().run(command);
            if render {
                v.render();
            }
        };
        if let Some(message) = confirm {
            self.confirm(message, apply);
        } else {
            apply(self);
        }
    }

    fn render(self: &Rc<Self>) {
        // Replacing widgets can synchronously bind rows and send actions.
        let (history, zoom, has_session) = {
            let d = self.desktop.borrow();
            (
                d.screen.page == Page::History,
                i32::from(d.screen.config.ui_zoom_percent),
                d.session.is_some(),
            )
        };
        if self.zoom.replace(zoom) != zoom {
            self.css.load_from_data(&format!(
                "{}\nwindow.syncclip {{ font-size: {}px; }}",
                include_str!("panel/style.css"),
                14 * zoom / 100
            ));
            self.list();
        }
        self.keycaps(false);
        let page = self.desktop.borrow().screen.page;
        for (p, b) in self.nav.borrow().iter() {
            if *p == page {
                b.add_css_class("sc-active");
            } else {
                b.remove_css_class("sc-active");
            }
        }
        self.hint.set_visible(history);
        self.fields.borrow_mut().clear();
        self.form.set_visible(!history);
        self.history.set_visible(history);
        self.form.set_child(None::<&gtk::Widget>);
        if !has_session {
            self.clear();
        }
        if history {
            self.search.grab_focus();
            return;
        }
        let container = gtk::Box::new(Vertical, 10);
        container.set_margin_end(8);
        let mut group = gtk::Box::new(Vertical, 8);
        group.add_css_class("sc-card");
        container.append(&group);
        for (index, element) in self.desktop.borrow().screen.elements.iter().enumerate() {
            let weak = Rc::downgrade(self);
            if (matches!(element, Element::Heading(_) | Element::Section(_)) && index > 0)
                || matches!(element, Element::Qr(_))
            {
                group = gtk::Box::new(Vertical, 8);
                group.add_css_class("sc-card");
                container.append(&group);
            }
            let form = gtk::Box::new(Vertical, 4);
            group.append(&form);
            if matches!(element, Element::Input(..) | Element::Check(..)) {
                self.fields.borrow_mut().push((index, form.clone()));
            }
            match element {
                Element::Heading(text)
                | Element::Section(text)
                | Element::Hint(text)
                | Element::Banner(text, None) => {
                    let label = note(text);
                    label.add_css_class(match element {
                        Element::Hint(_) => "sc-muted",
                        Element::Banner(..) => "sc-banner",
                        _ => "sc-heading",
                    });
                    form.append(&label);
                }
                Element::Code(code) => form.append(&note(&code.0)),
                Element::Input(field, title, value) => {
                    form.append(&note(title));
                    let entry = gtk::Entry::builder()
                        .visibility(!field.secret())
                        .text(value)
                        .build();
                    if field.secret() {
                        entry.set_input_purpose(gtk::InputPurpose::Password);
                    }
                    entry.connect_changed(move |entry| {
                        if let Some(view) = weak.upgrade()
                            && let Some(Element::Input(_, _, text)) =
                                view.desktop.borrow_mut().screen.elements.get_mut(index)
                        {
                            *text = entry.text().into();
                        }
                    });
                    form.append(&entry);
                }
                Element::Check(_, title, enabled) => {
                    let check = gtk::CheckButton::with_label(title);
                    check.set_active(*enabled);
                    check.connect_toggled(move |b| {
                        if let Some(view) = weak.upgrade()
                            && let Some(Element::Check(_, _, value)) =
                                view.desktop.borrow_mut().screen.elements.get_mut(index)
                        {
                            *value = b.is_active();
                        }
                    });
                    form.append(&check);
                }
                Element::Button(title, cmd)
                | Element::PrimaryButton(title, cmd)
                | Element::DangerButton(title, cmd)
                | Element::Banner(title, Some(cmd)) => {
                    let button = gtk::Button::with_label(title);
                    match element {
                        Element::PrimaryButton(..) => button.add_css_class("suggested-action"),
                        Element::DangerButton(..) => button.add_css_class("destructive-action"),
                        Element::Banner(..) => button.add_css_class("sc-banner"),
                        _ => (),
                    }
                    let cmd = *cmd;
                    button.connect_clicked(move |_| {
                        if let Some(view) = weak.upgrade() {
                            view.run(cmd)
                        }
                    });
                    form.append(&button);
                }
                Element::Qr(matrix) => {
                    let area = gtk::DrawingArea::new();
                    let qr = matrix.clone();
                    let width = i32::from(qr.width);
                    area.set_content_height((width + 8) * 4);
                    area.set_draw_func(move |_, ctx, w, h| {
                        ctx.set_antialias(gtk::cairo::Antialias::None);
                        ctx.set_source_rgb(1.0, 1.0, 1.0);
                        if ctx.paint().is_err() {
                            return;
                        }
                        ctx.set_source_rgb(0.0, 0.0, 0.0);
                        let step = w.min(h) / (width + 8);
                        for (i, &m) in qr.modules.iter().enumerate() {
                            if m != 0 {
                                let x = (w - step * width) / 2 + i as i32 % width * step;
                                let y = (h - step * width) / 2 + i as i32 / width * step;
                                ctx.rectangle(x.into(), y.into(), step.into(), step.into());
                            }
                        }
                        if let Err(e) = ctx.fill() {
                            eprintln!("QR: {e}");
                        }
                    });
                    form.add_css_class("sc-qr-frame");
                    area.set_content_width((width + 8) * 4);
                    area.set_halign(gtk::Align::Center);
                    form.append(&area);
                }
            }
        }
        self.disclose();
        self.form.set_child(Some(&container));
        self.form.vadjustment().set_value(0.0);
    }

    fn disclose(&self) {
        let d = self.desktop.borrow();
        let mode = d.screen.disclosure();
        for (i, group) in self.fields.borrow().iter() {
            if let Some(element) = d.screen.elements.get(*i) {
                group.set_visible(mode.visible(element));
            }
        }
    }

    fn tick(self: &Rc<Self>, app: &gtk::Application) -> glib::ControlFlow {
        if self.confirming.get() {
            return glib::ControlFlow::Continue;
        }
        if self.window.is_visible() && self.desktop.borrow_mut().tick() {
            self.render();
        }
        if self.alt.get() {
            self.keycaps(true);
        }
        if self.form.is_visible() {
            self.disclose();
        }
        let next = || {
            self.desktop
                .borrow()
                .session
                .as_ref()
                .and_then(|s| s.poll())
        };
        while let Some(patch) = next() {
            match patch {
                Patch::ResetSnapshot { .. } | Patch::ApplyPatch { .. }
                    if self.window.is_visible() =>
                {
                    self.refresh(patch)
                }
                Patch::ThumbnailReady {
                    item_id,
                    content_rev,
                    path,
                } if self.window.is_visible() => {
                    let index = self
                        .rows
                        .borrow()
                        .items
                        .iter()
                        .position(|r| r.item_id == item_id && r.record_rev == content_rev);
                    if let Some(i) = index {
                        self.images.borrow_mut().insert(item_id, path);
                        self.model.items_changed(i as u32, 1, 1);
                    }
                }
                Patch::ThumbnailFailed { error, .. } => {
                    self.desktop.borrow_mut().notify(Notice::Error, error)
                }
                Patch::StatusUpdated(s) => {
                    let mut d = self.desktop.borrow_mut();
                    d.screen.runtime.pending = s.pending;
                    d.screen.runtime.online = s.online
                }
                Patch::RosterChanged { pending } => {
                    self.desktop.borrow_mut().screen.runtime.pending_approvals = pending
                }
                Patch::CommandResult(r) => {
                    if let Some(error) = r.error {
                        self.desktop.borrow_mut().notify(Notice::Error, error);
                    } else if r.handoff {
                        self.window.hide();
                        self.clear();
                    } else if r.copied {
                        self.desktop
                            .borrow_mut()
                            .notify(Notice::Copied, "已复制到剪贴板 · 按 Ctrl+V 粘贴");
                    } else if r.item_id.is_none() {
                        self.deselect();
                        self.desktop
                            .borrow_mut()
                            .notify(Notice::Batch, "已完成批量操作");
                    }
                }
                Patch::ShouldExit if self.window.is_visible() => self.reopen(),
                Patch::ShouldExit => {
                    app.quit();
                    return glib::ControlFlow::Break;
                }
                _ => (),
            }
        }
        let (busy, pending) = {
            let d = self.desktop.borrow();
            (d.busy(), d.screen.runtime.pending_approvals)
        };
        self.form.set_sensitive(!busy);
        if pending > 0 {
            let title = format!("有 {pending} 台新设备等待审批 · 查看");
            if self.banner.label().as_deref() != Some(&title) {
                self.banner.set_label(&title);
            }
        }
        self.banner.set_visible(pending > 0);
        let d = self.desktop.borrow();
        let runtime = &d.screen.runtime;
        let (connection, title) = status(runtime);
        let icon = match connection {
            Connection::Online => "sc-dot-online",
            Connection::Paused => "sc-dot-paused",
            Connection::Offline => "sc-dot-offline",
            Connection::Error => "sc-dot-error",
        };
        if !self.dot.has_css_class(icon) {
            self.dot.set_css_classes(&[icon]);
        }
        if self.summary.text() != title {
            self.summary.set_text(title);
        }
        let label;
        let title = if busy {
            "正在处理…"
        } else if connection == Connection::Online {
            label = format!("已连接 · 待同步 {}", runtime.pending);
            &label
        } else {
            title
        };
        if self.status.text() != title {
            self.status.set_text(title);
        }
        if let Some(toast) = &d.toast {
            if self.feedback.text() != toast.text {
                self.feedback.set_text(&toast.text);
            }
            if toast.kind == Notice::Error {
                self.feedback.add_css_class("error");
            } else {
                self.feedback.remove_css_class("error");
            }
        }
        self.toast.set_reveal_child(d.toast.is_some());
        glib::ControlFlow::Continue
    }

    fn reopen(&self) {
        let mut d = self.desktop.borrow_mut();
        if let Some(session) = &mut d.session
            && let Err(error) = session.reopen(self.search.text().into(), filter(self.filter.get()))
        {
            d.notify(Notice::Error, error.to_string());
        }
    }

    fn batch(self: &Rc<Self>, n: usize) {
        let ids = self.checked.borrow().ids();
        if ids.is_empty() {
            if let Some(id) = self.selected() {
                match n {
                    0 => self.send(Action::ToggleStar(id)),
                    1 => self.send(Action::TogglePin(id)),
                    2 => self.send(if self.filter.get() == 6 {
                        Action::Restore(id)
                    } else {
                        Action::Delete(id)
                    }),
                    _ => self
                        .desktop
                        .borrow_mut()
                        .notify(Notice::Info, "请先勾选记录"),
                }
            }
            return;
        }
        match n {
            0 => self.send(Action::BatchStar(ids, true)),
            1 => self.send(Action::BatchPin(ids, true)),
            2 => self.send(Action::BatchDelete(ids, self.filter.get() != 6)),
            3 => self.confirm(PURGE_WARNING, move |view| {
                view.send(Action::BatchPurge(ids.clone()))
            }),
            _ => self.deselect(),
        }
    }

    fn setup(self: &Rc<Self>, app: &gtk::Application) {
        let panel = gtk::Box::new(Vertical, 8);
        for set in [
            gtk::Box::set_margin_top,
            gtk::Box::set_margin_bottom,
            gtk::Box::set_margin_start,
            gtk::Box::set_margin_end,
        ] {
            set(&panel, 12);
        }
        let nav = gtk::Box::new(Horizontal, 6);
        nav.add_css_class("sc-nav");
        for (title, page) in [
            ("历史", Page::History),
            ("添加设备", Page::Invite),
            ("设置", Page::Settings),
        ] {
            let b = gtk::Button::with_label(title);
            let v = self.clone();
            b.connect_clicked(move |_| v.run(Command::Go(page)));
            self.nav.borrow_mut().push((page, b.clone()));
            nav.append(&b);
        }
        self.summary.add_css_class("sc-badge");
        self.summary.set_halign(gtk::Align::End);
        self.summary.set_hexpand(true);
        nav.append(&self.summary);
        panel.append(&nav);
        self.keyboard();
        let v = self.clone();
        self.banner
            .connect_clicked(move |_| v.run(Command::Go(Page::Vault)));
        self.banner.set_visible(false);
        panel.append(&self.banner);
        self.search.set_placeholder_text(Some("搜索剪贴板历史"));
        self.history.append(&self.search);
        let v = self.clone();
        let seq = Cell::new(0);
        self.search.connect_changed(move |s| {
            seq.set(seq.get() + 1);
            v.deselect();
            v.send(Action::SetQuery {
                query_id: seq.get(),
                text: s.text().into(),
            });
        });
        let v = self.clone();
        self.search.connect_activate(move |_| {
            if !v.composing.get() {
                v.activate(false);
            }
        });
        let weak = Rc::downgrade(self);
        self.search.connect_stop_search(move |_| {
            if let Some(v) = weak.upgrade()
                && !v.composing.get()
            {
                v.window.close();
            }
        });
        let filters = gtk::Box::new(Horizontal, 4);
        let grid = gtk::ToggleButton::with_label("网格");
        let trash = gtk::Button::with_label("移入回收站");
        let purge = gtk::Button::with_label("永久删除");
        purge.set_visible(false);
        let first = gtk::ToggleButton::with_label(FILTERS[0]);
        first.set_active(true);
        for (i, title) in FILTERS.iter().enumerate() {
            let button = if i == 0 {
                first.clone()
            } else {
                let button = gtk::ToggleButton::with_label(title);
                button.set_group(Some(&first));
                button
            };
            let (v, g, t, p) = (self.clone(), grid.clone(), trash.clone(), purge.clone());
            button.connect_toggled(move |b| {
                if b.is_active() {
                    v.filter.set(i);
                    v.deselect();
                    t.set_label(if i == 6 { "恢复" } else { "移入回收站" });
                    p.set_visible(i == 6);
                    g.set_active(i == 2);
                    v.send(Action::SetFilter(filter(i)));
                }
            });
            button.add_css_class("sc-pill");
            filters.append(&button);
        }
        let v = self.clone();
        grid.connect_toggled(move |g| {
            v.grid.set(g.is_active());
            v.list();
        });
        grid.add_css_class("sc-pill");
        filters.append(&grid);
        let batch = gtk::Box::new(Horizontal, 5);
        batch.append(&self.count);
        self.count();
        for (i, b) in [
            gtk::Button::with_label("星标"),
            gtk::Button::with_label("置顶"),
            trash,
            purge,
            gtk::Button::with_label("清空选择"),
        ]
        .into_iter()
        .enumerate()
        {
            let v = self.clone();
            b.connect_clicked(move |_| v.batch(i));
            batch.append(&b);
        }
        let strip = |row: &gtk::Box| {
            gtk::ScrolledWindow::builder()
                .vscrollbar_policy(gtk::PolicyType::Never)
                .child(row)
                .build()
        };
        self.history.append(&strip(&filters));
        self.batch_bar.set_child(Some(&strip(&batch)));
        self.history.append(&self.batch_bar);
        let empty = gtk::Box::new(Vertical, 9);
        empty.set_halign(gtk::Align::Center);
        empty.set_valign(gtk::Align::Center);
        empty.add_css_class("sc-card");
        let image = gtk::Image::from_icon_name("edit-paste-symbolic");
        image.set_pixel_size(42);
        empty.append(&image);
        self.empty_title.add_css_class("sc-heading");
        self.empty_hint.add_css_class("sc-muted");
        empty.append(&self.empty_title);
        empty.append(&self.empty_hint);
        self.stack.add_named(&self.scroller, Some("list"));
        self.stack.add_named(&empty, Some("empty"));
        self.stack.set_vexpand(true);
        self.history.append(&self.stack);
        self.history.set_visible(false);
        panel.append(&self.history);
        panel.append(&self.form);
        let footer = gtk::Box::new(Horizontal, 7);
        footer.add_css_class("sc-status-bar");
        footer.append(&self.dot);
        self.status.set_hexpand(true);
        footer.append(&self.status);
        self.hint.add_css_class("sc-muted");
        footer.append(&self.hint);
        let bar = gtk::Box::new(Horizontal, 6);
        bar.add_css_class("sc-toast");
        self.feedback.set_hexpand(true);
        bar.append(&self.feedback);
        let close = gtk::Button::from_icon_name("window-close-symbolic");
        close.set_tooltip_text(Some("关闭提示"));
        close.add_css_class("flat");
        let weak = Rc::downgrade(self);
        close.connect_clicked(move |_| {
            if let Some(v) = weak.upgrade() {
                v.desktop.borrow_mut().toast = None;
            }
        });
        bar.append(&close);
        self.toast.set_child(Some(&bar));
        self.toast
            .set_transition_type(gtk::RevealerTransitionType::SlideUp);
        panel.append(&self.toast);
        panel.append(&footer);
        self.window.set_child(Some(&panel));
        self.window.add_css_class("syncclip");
        gtk::style_context_add_provider_for_display(
            &WidgetExt::display(&self.window),
            &self.css,
            gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
        );
        let (v, app) = (self.clone(), app.clone());
        self.window.connect_close_request(move |win| {
            let warning = v
                .desktop
                .borrow()
                .screen
                .confirmation(Command::Go(Page::History));
            if let Some(text) = warning {
                let app = app.clone();
                v.confirm(text, move |_| app.quit());
                return glib::Propagation::Stop;
            }
            win.hide();
            v.clear();
            if v.desktop.borrow().screen.page == Page::History
                && v.desktop.borrow().session.is_some()
            {
                v.send(Action::WindowHidden);
            } else {
                app.quit();
            }
            glib::Propagation::Stop
        });
        self.window.present();
    }
}

pub fn connect(app: &gtk::Application) {
    let active: RefCell<Weak<View>> = RefCell::default();
    app.connect_command_line(move |app, cli| {
        let page = Page::launch(
            cli.arguments()
                .get(1)
                .and_then(|s| s.to_str())
                .unwrap_or_default(),
        );
        if let Some(view) = active.borrow().upgrade() {
            if !view.window.is_visible() {
                view.reopen();
            }
            view.desktop.borrow_mut().open(page);
            view.window.present();
            return glib::ExitCode::SUCCESS;
        }
        let window = gtk::ApplicationWindow::builder()
            .application(app)
            .title("SyncClipboard")
            .default_width(640)
            .default_height(660)
            .build();
        let desktop = match Desktop::new(page) {
            Ok(d) => d,
            Err(e) => {
                window.set_child(Some(&note(&format!(
                    "无法启动 SyncClipboard 后台服务 · {e}"
                ))));
                window.present();
                return glib::ExitCode::FAILURE;
            }
        };
        let model = gtk::StringList::new(&[]);
        let selection = gtk::SingleSelection::new(Some(model.clone()));
        let view = Rc::new(View {
            desktop: RefCell::new(desktop),
            window,
            model,
            selection,
            status: note("正在连接…"),
            banner: gtk::Button::new(),
            history: gtk::Box::new(Vertical, 6),
            search: gtk::SearchEntry::new(),
            composing: Cell::default(),
            count: note(""),
            css: gtk::CssProvider::new(),
            form: gtk::ScrolledWindow::builder().vexpand(true).build(),
            scroller: gtk::ScrolledWindow::builder().vexpand(true).build(),
            filter: Cell::default(),
            grid: Cell::default(),
            zoom: Cell::default(),
            images: RefCell::default(),
            rows: RefCell::default(),
            checked: RefCell::default(),
            cards: RefCell::default(),
            alt: Cell::default(),
            batch_bar: gtk::Revealer::new(),
            toast: gtk::Revealer::new(),
            feedback: note(""),
            dot: note("●"),
            summary: note(""),
            hint: note("↑↓ 选择 · ⏎ 粘贴 · ⇧⏎ 纯文本 · Esc 关闭"),
            nav: RefCell::default(),
            stack: gtk::Stack::new(),
            empty_title: gtk::Label::new(None),
            empty_hint: gtk::Label::new(None),
            fields: RefCell::default(),
            confirming: Cell::default(),
        });
        *active.borrow_mut() = Rc::downgrade(&view);
        view.setup(app);
        let pressure = gtk::gio::MemoryMonitor::dup_default();
        let v = view.clone();
        pressure.connect_low_memory_warning(move |_, _| v.send(Action::MemoryPressure));
        let app = app.clone();
        glib::timeout_add_local(Duration::from_millis(50), move || {
            let _keep_monitor = &pressure;
            view.tick(&app)
        });
        glib::ExitCode::SUCCESS
    });
}
