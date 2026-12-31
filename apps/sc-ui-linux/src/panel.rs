use gtk::{
    Orientation::{Horizontal, Vertical},
    gdk, glib,
    prelude::*,
};
use sc_ui_core::{
    Activation, HistoryFilter, HistoryKind, ItemId, Rows, Session, UiAction as Action,
    UiPatch as Patch, label,
};
use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    path::PathBuf,
    rc::Rc,
    time::Duration,
};

struct View {
    session: RefCell<Session>,
    rows: RefCell<Rows>,
    images: RefCell<HashMap<ItemId, PathBuf>>,
    model: gtk::StringList,
    selection: gtk::SingleSelection,
}

fn history_filter(index: u32) -> HistoryFilter {
    HistoryFilter {
        starred: (index == 1).then_some(true),
        pinned: (index == 2).then_some(true),
        deleted: index == 3,
        ..Default::default()
    }
}

impl View {
    fn send(&self, action: Action) {
        let _ = self.session.borrow().send(action);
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
            self.send(Action::CloseRequested {
                handoff_paste: Some(Activation {
                    item_id,
                    plain_text_only: false,
                }),
            });
        }
    }

    fn clear(&self) {
        self.images.borrow_mut().clear();
        self.model.splice(0, self.model.n_items(), &[]);
    }

    fn refresh(&self, patch: Patch) {
        let reset = matches!(patch, Patch::ResetSnapshot { .. });
        let selected = self.selected();
        if !self.rows.borrow_mut().apply(patch, &self.session.borrow()) {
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

    fn list(self: &Rc<Self>) -> gtk::ListView {
        let factory = gtk::SignalListItemFactory::new();
        factory.connect_setup(|_, object| {
            let item = object.downcast_ref::<gtk::ListItem>().expect("list item");
            let card = gtk::Box::new(Horizontal, 10);
            card.set_margin_top(8);
            card.set_margin_bottom(8);
            card.set_margin_start(10);
            let image = gtk::Image::builder().pixel_size(64).build();
            let text = gtk::Label::builder()
                .xalign(0.0)
                .wrap(true)
                .wrap_mode(gtk::pango::WrapMode::WordChar)
                .lines(4)
                .ellipsize(gtk::pango::EllipsizeMode::End)
                .hexpand(true)
                .build();
            card.append(&image);
            card.append(&text);
            item.set_child(Some(&card));
        });
        let view = self.clone();
        factory.connect_bind(move |_, object| {
            let item = object.downcast_ref::<gtk::ListItem>().expect("list item");
            let card = item.child().expect("card");
            let image = card
                .first_child()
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
                .and_downcast::<gtk::Image>()
            {
                image.clear();
            }
        });
        let list = gtk::ListView::new(Some(self.selection.clone()), Some(factory));
        let view = self.clone();
        list.connect_activate(move |_, index| {
            view.selection.set_selected(index);
            view.activate();
        });
        list
    }
}

pub fn show(app: &gtk::Application) {
    if let Some(window) = app.windows().first() {
        window.present();
        return;
    }
    let Ok(session) = Session::local() else {
        eprintln!("Cannot open history session");
        app.quit();
        return;
    };
    let model = gtk::StringList::new(&[]);
    let selection = gtk::SingleSelection::new(Some(model.clone()));
    let view = Rc::new(View {
        session: RefCell::new(session),
        rows: Default::default(),
        images: Default::default(),
        model,
        selection,
    });
    let window = gtk::ApplicationWindow::builder()
        .application(app)
        .title("SyncClipboard")
        .default_width(460)
        .default_height(560)
        .build();
    let panel = gtk::Box::new(Vertical, 8);
    for set in [
        gtk::Box::set_margin_top,
        gtk::Box::set_margin_bottom,
        gtk::Box::set_margin_start,
        gtk::Box::set_margin_end,
    ] {
        set(&panel, 12);
    }
    let search = gtk::SearchEntry::new();
    search.set_placeholder_text(Some("搜索剪贴板历史"));
    panel.append(&search);
    let toolbar = gtk::Box::new(Horizontal, 6);
    let filter = gtk::DropDown::from_strings(&["全部", "星标", "置顶", "回收站"]);
    toolbar.append(&filter);
    let v = view.clone();
    filter.connect_selected_notify(move |filter| {
        v.send(Action::SetFilter(history_filter(filter.selected())));
    });
    for (title, action) in [
        ("星标", Action::ToggleStar as fn(ItemId) -> Action),
        ("置顶", Action::TogglePin),
        ("删除", Action::Delete),
        ("恢复", Action::Restore),
    ] {
        let button = gtk::Button::with_label(title);
        let v = view.clone();
        button.connect_clicked(move |_| {
            if let Some(id) = v.selected() {
                v.send(action(id));
            }
        });
        toolbar.append(&button);
    }
    panel.append(&toolbar);
    let list = view.list();
    panel.append(
        &gtk::ScrolledWindow::builder()
            .child(&list)
            .vexpand(true)
            .build(),
    );
    let status = gtk::Label::builder()
        .xalign(0.0)
        .ellipsize(gtk::pango::EllipsizeMode::End)
        .build();
    panel.append(&status);
    window.set_child(Some(&panel));
    let v = view.clone();
    let seq = Cell::new(0);
    search.connect_changed(move |s| {
        seq.set(seq.get() + 1);
        v.send(Action::SetQuery {
            query_id: seq.get(),
            text: s.text().into(),
        });
    });
    let v = view.clone();
    search.connect_activate(move |_| v.activate());
    let weak = window.downgrade();
    search.connect_stop_search(move |_| {
        if let Some(win) = weak.upgrade() {
            win.close();
        }
    });
    let v = view.clone();
    window.connect_close_request(move |win| {
        win.hide();
        v.clear();
        v.send(Action::WindowHidden);
        glib::Propagation::Stop
    });
    let v = view.clone();
    let entry = search.clone();
    let reopen = move || {
        v.session
            .borrow_mut()
            .reopen(entry.text().into(), history_filter(filter.selected()))
    };
    let shown = Cell::new(false);
    let on_show = reopen.clone();
    window.connect_show(move |_| {
        if shown.replace(true)
            && let Err(error) = on_show()
        {
            eprintln!("Cannot reopen history session: {error}");
        }
    });
    let v = view.clone();
    let pressure = gtk::gio::MemoryMonitor::dup_default();
    pressure.connect_low_memory_warning(move |_, _| v.send(Action::MemoryPressure));
    let app = app.clone();
    let win = window.clone();
    glib::timeout_add_local(Duration::from_millis(50), move || {
        let _keep_monitor = &pressure;
        let next = || view.session.borrow().poll();
        while let Some(patch) = next() {
            match patch {
                Patch::ResetSnapshot { .. } | Patch::ApplyPatch { .. } if win.is_visible() => {
                    view.refresh(patch)
                }
                Patch::ThumbnailReady {
                    item_id,
                    content_rev,
                    path,
                } if win.is_visible() => {
                    let index = view
                        .rows
                        .borrow()
                        .items
                        .iter()
                        .position(|r| r.item_id == item_id && r.record_rev == content_rev);
                    if let Some(i) = index {
                        view.images.borrow_mut().insert(item_id, path);
                        view.model.items_changed(i as u32, 1, 1);
                    }
                }
                Patch::ThumbnailFailed { error, .. } => status.set_text(&error),
                Patch::StatusUpdated(s) => {
                    status.set_text(if s.online { "在线" } else { "离线" })
                }
                Patch::CommandResult(r) => {
                    if let Some(error) = r.error {
                        status.set_text(&error);
                    } else if r.handoff {
                        win.hide();
                        view.clear();
                    }
                }
                Patch::ShouldExit if win.is_visible() && reopen().is_ok() => continue,
                Patch::ShouldExit => {
                    app.quit();
                    return glib::ControlFlow::Break;
                }
                _ => (),
            }
        }
        glib::ControlFlow::Continue
    });
    window.present();
    search.grab_focus();
}
