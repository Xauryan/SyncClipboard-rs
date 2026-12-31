use gtk::{
    Orientation::{Horizontal, Vertical},
    gdk, glib,
    prelude::*,
};
use sc_ui_core::{
    Activation, HistoryKind, ItemId, Rows, SelectionSet, UiAction as Action, UiPatch as Patch,
    desktop::{Command, Desktop, Element, FILTERS, PURGE_WARNING, Page, filter},
    label,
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
    paste: Cell<Option<ItemId>>,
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
            self.desktop.borrow_mut().message = error.to_string();
        }
    }
    fn selected(&self) -> Option<ItemId> {
        self.rows
            .borrow()
            .items
            .get(self.selection.selected() as usize)
            .map(|row| row.item_id)
    }
    fn activate(&self) {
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
                self.paste.set(Some(item_id));
                self.send(Action::Activate {
                    item_id,
                    plain_text_only: false,
                });
            } else {
                self.send(Action::CloseRequested {
                    handoff_paste: Some(Activation {
                        item_id,
                        plain_text_only: false,
                    }),
                });
            }
        }
    }

    fn count(&self) {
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
        let first = if reset { 0 } else { self.model.n_items() };
        let labels: Vec<_> = self
            .rows
            .borrow()
            .items
            .iter()
            .skip(first as usize)
            .map(label)
            .collect();
        let refs: Vec<_> = labels.iter().map(String::as_str).collect();
        self.model
            .splice(first, self.model.n_items() - first, &refs);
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
            let card = gtk::Box::new(if grid { Vertical } else { Horizontal }, 8);
            card.set_margin_top(6);
            card.set_margin_bottom(6);
            card.set_margin_start(8);
            let check = gtk::CheckButton::new();
            check.set_tooltip_text(Some("勾选此记录"));
            check.set_halign(gtk::Align::Start);
            let row_item = item.downgrade();
            let owner = weak.clone();
            check.connect_toggled(move |check| {
                let (Some(item), Some(view)) = (row_item.upgrade(), owner.upgrade()) else {
                    return;
                };
                let Some(id) = view
                    .rows
                    .borrow()
                    .items
                    .get(item.position() as usize)
                    .map(|r| r.item_id)
                else {
                    return;
                };
                if view.checked.borrow().contains(&id) != check.is_active() {
                    view.checked.borrow_mut().toggle(id);
                    view.count();
                }
            });
            let image = gtk::Image::builder().pixel_size(size).build();
            let text = gtk::Label::builder()
                .xalign(0.0)
                .wrap(true)
                .wrap_mode(gtk::pango::WrapMode::WordChar)
                .lines(if grid { 2 } else { 4 })
                .ellipsize(gtk::pango::EllipsizeMode::End)
                .hexpand(true)
                .build();
            card.append(&check);
            card.append(&image);
            card.append(&text);
            item.set_child(Some(&card));
        });
        let weak = Rc::downgrade(self);
        factory.connect_bind(move |_, object| {
            let Some(view) = weak.upgrade() else { return };
            let item = object.downcast_ref::<gtk::ListItem>().expect("list item");
            let card = item.child().expect("card");
            let check = card
                .first_child()
                .and_downcast::<gtk::CheckButton>()
                .expect("check");
            let image = check
                .next_sibling()
                .and_downcast::<gtk::Image>()
                .expect("image");
            let text = card
                .last_child()
                .and_downcast::<gtk::Label>()
                .expect("text");
            let index = item.position() as usize;
            let rows = view.rows.borrow();
            let Some(row) = rows.items.get(index) else {
                return;
            };
            let checked = view.checked.borrow().contains(&row.item_id);
            check.set_active(checked);
            text.set_text(&label(row));
            image.clear();
            image.set_visible(row.kind == HistoryKind::Image);
            if row.kind == HistoryKind::Image {
                let path = view.images.borrow().get(&row.item_id).cloned();
                if let Some(path) = path {
                    if let Ok(texture) = gdk::Texture::from_filename(path) {
                        image.set_paintable(Some(&texture));
                    } else {
                        view.images.borrow_mut().remove(&row.item_id);
                        view.send(Action::ThumbnailUnavailable {
                            item_id: row.item_id,
                            content_rev: row.record_rev,
                        });
                    }
                } else {
                    view.send(Action::RequestThumbnails(vec![row.item_id]));
                }
            }
            if rows.has_more && index + 12 >= rows.items.len() {
                view.send(Action::ViewportChanged {
                    first_index: index,
                    visible_count: 1,
                });
            }
        });
        factory.connect_unbind(|_, object| {
            if let Some(image) = object
                .downcast_ref::<gtk::ListItem>()
                .and_then(|i| i.child())
                .and_then(|c| c.first_child())
                .and_then(|c| c.next_sibling())
                .and_downcast::<gtk::Image>()
            {
                image.clear();
            }
        });
        let weak = Rc::downgrade(self);
        let activate = move |index| {
            if let Some(view) = weak.upgrade() {
                view.selection.set_selected(index);
                view.activate();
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
                "window.syncclip {{ font-size: {}px; }}",
                15 * zoom / 100
            ));
            self.list();
        }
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
        let form = gtk::Box::new(Vertical, 10);
        for (index, element) in self.desktop.borrow().screen.elements.iter().enumerate() {
            let weak = Rc::downgrade(self);
            match element {
                Element::Note(text) => form.append(&note(text)),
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
                Element::Button(title, cmd) => {
                    let button = gtk::Button::with_label(title);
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
                    form.append(&area);
                }
            }
        }
        self.form.set_child(Some(&form));
        self.form.vadjustment().set_value(0.0);
    }

    fn tick(self: &Rc<Self>, app: &gtk::Application) -> glib::ControlFlow {
        if self.confirming.get() {
            return glib::ControlFlow::Continue;
        }
        if self.window.is_visible() && self.desktop.borrow_mut().tick() {
            self.render();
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
                Patch::ThumbnailFailed { error, .. } => self.desktop.borrow_mut().message = error,
                Patch::StatusUpdated(s) => {
                    self.desktop.borrow_mut().screen.runtime.online = s.online
                }
                Patch::RosterChanged { pending } => {
                    self.desktop.borrow_mut().screen.runtime.pending_approvals = pending
                }
                Patch::CommandResult(r) => {
                    if let Some(error) = r.error {
                        self.desktop.borrow_mut().message = error;
                        self.paste.set(None);
                    } else if r.handoff {
                        self.window.hide();
                        self.clear();
                    } else if r.item_id.is_none() {
                        self.deselect();
                        self.desktop.borrow_mut().message = "已完成批量操作".into();
                    } else if self.paste.get() == r.item_id {
                        self.paste.set(None);
                        const HINT: &str = "已复制到剪贴板，按 Ctrl+V 粘贴";
                        self.desktop.borrow_mut().message = HINT.into();
                        let weak = Rc::downgrade(self);
                        glib::timeout_add_local_once(Duration::from_secs(4), move || {
                            if let Some(view) = weak.upgrade() {
                                let mut d = view.desktop.borrow_mut();
                                if d.message == HINT {
                                    d.message.clear();
                                }
                            }
                        });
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
        let status = if !d.message.is_empty() {
            &d.message
        } else if runtime.paused {
            "同步已暂停"
        } else if runtime.state == sc_ui_core::SessionState::Unpaired {
            "尚未配对"
        } else if runtime.online {
            "同步在线"
        } else {
            "离线"
        };
        if self.status.text() != status {
            self.status.set_text(status);
        }
        glib::ControlFlow::Continue
    }

    fn reopen(&self) {
        let mut d = self.desktop.borrow_mut();
        if let Some(session) = &mut d.session
            && let Err(error) = session.reopen(self.search.text().into(), filter(self.filter.get()))
        {
            d.message = error.to_string();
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
                    _ => self.desktop.borrow_mut().message = "请先勾选记录".into(),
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
        for (title, page) in [
            ("历史", Page::History),
            ("添加设备", Page::Invite),
            ("设置", Page::Settings),
        ] {
            let b = gtk::Button::with_label(title);
            let v = self.clone();
            b.connect_clicked(move |_| v.desktop.borrow_mut().open(page));
            nav.append(&b);
        }
        panel.append(&nav);
        let v = self.clone();
        self.banner
            .connect_clicked(move |_| v.desktop.borrow_mut().open(Page::Vault));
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
        self.search.connect_activate(move |_| v.activate());
        let weak = self.window.downgrade();
        self.search.connect_stop_search(move |_| {
            if let Some(win) = weak.upgrade() {
                win.close();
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
            filters.append(&button);
        }
        let v = self.clone();
        grid.connect_toggled(move |g| {
            v.grid.set(g.is_active());
            v.list();
        });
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
        for row in [filters, batch] {
            self.history.append(
                &gtk::ScrolledWindow::builder()
                    .vscrollbar_policy(gtk::PolicyType::Never)
                    .child(&row)
                    .build(),
            );
        }
        self.history.append(&self.scroller);
        self.history.set_visible(false);
        panel.append(&self.history);
        panel.append(&self.form);
        panel.append(&self.status);
        self.window.set_child(Some(&panel));
        self.window.add_css_class("syncclip");
        gtk::style_context_add_provider_for_display(
            &WidgetExt::display(&self.window),
            &self.css,
            gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
        );
        let (v, app) = (self.clone(), app.clone());
        self.window.connect_close_request(move |win| {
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
            paste: Cell::default(),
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
