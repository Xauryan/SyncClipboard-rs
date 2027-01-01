use super::*;
use gtk::{Align, pango::EllipsizeMode};
use sc_ui_core::desktop::row_text;

pub(super) struct Card {
    pub item: glib::WeakRef<gtk::ListItem>,
    pub root: gtk::Overlay,
    pub check: gtk::CheckButton,
    pub image: gtk::Image,
    pub keys: gtk::Label,
    pub actions: gtk::Box,
    pub badge: gtk::Label,
    title: gtk::Label,
    detail: gtk::Label,
    star: gtk::Button,
    delete: gtk::Button,
}

fn icon(name: &str, title: &str) -> gtk::Button {
    let button = gtk::Button::from_icon_name(name);
    button.add_css_class("flat");
    button.set_tooltip_text(Some(title));
    button
}

impl Card {
    pub fn new(item: &gtk::ListItem, view: &Rc<View>, grid: bool, size: i32) -> Self {
        let root = gtk::Overlay::new();
        root.add_css_class("sc-row");
        let body = gtk::Box::new(if grid { Vertical } else { Horizontal }, 8);
        let check = gtk::CheckButton::new();
        check.set_tooltip_text(Some("勾选此记录"));
        check.set_halign(Align::Start);
        let row = item.downgrade();
        let weak = Rc::downgrade(view);
        check.connect_toggled(move |check| {
            let (Some(item), Some(view)) = (row.upgrade(), weak.upgrade()) else {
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
        image.add_css_class("sc-thumb");
        let text = gtk::Box::new(Vertical, 4);
        let line = gtk::Box::new(Horizontal, 5);
        let title = gtk::Label::builder()
            .xalign(0.)
            .hexpand(true)
            .ellipsize(EllipsizeMode::End)
            .build();
        title.add_css_class("sc-row-title");
        let badge = gtk::Label::builder()
            .ellipsize(EllipsizeMode::End)
            .max_width_chars(if grid { 10 } else { 26 })
            .build();
        badge.add_css_class("sc-badge");
        let detail = gtk::Label::builder()
            .xalign(0.)
            .wrap(true)
            .lines(2)
            .wrap_mode(gtk::pango::WrapMode::WordChar)
            .ellipsize(EllipsizeMode::End)
            .build();
        detail.add_css_class("sc-muted");
        let keys = gtk::Label::new(None);
        keys.add_css_class("sc-keycap");
        keys.set_halign(Align::End);
        keys.set_valign(Align::Start);
        keys.set_visible(false);
        line.append(&title);
        line.append(&badge);
        text.append(&line);
        text.append(&detail);
        body.append(&check);
        body.append(&image);
        body.append(&text);
        root.set_child(Some(&body));
        let actions = gtk::Box::new(Horizontal, 2);
        actions.add_css_class("sc-actions");
        actions.set_halign(Align::End);
        actions.set_valign(Align::Start);
        actions.set_visible(false);
        let star = icon("non-starred-symbolic", "星标");
        let delete = icon("user-trash-symbolic", "移入回收站");
        let copy = icon("edit-copy-symbolic", "复制");
        for (i, button) in [&copy, &star, &delete].into_iter().enumerate() {
            let row = item.downgrade();
            let weak = Rc::downgrade(view);
            button.connect_clicked(move |_| {
                let (Some(item), Some(view)) = (row.upgrade(), weak.upgrade()) else {
                    return;
                };
                let rows = view.rows.borrow();
                let Some(row) = rows.items.get(item.position() as usize) else {
                    return;
                };
                let id = row.item_id;
                view.send(match i {
                    0 => Action::Activate {
                        item_id: id,
                        plain_text_only: false,
                    },
                    1 => Action::ToggleStar(id),
                    _ if row.deleted => Action::Restore(id),
                    _ => Action::Delete(id),
                });
            });
            actions.append(button);
        }
        root.add_overlay(&actions);
        root.add_overlay(&keys);
        let motion = gtk::EventControllerMotion::new();
        let (a, weak) = (actions.clone(), Rc::downgrade(view));
        motion.connect_enter(move |_, _, _| {
            a.set_visible(weak.upgrade().is_some_and(|v| !v.alt.get()));
        });
        let a = actions.clone();
        motion.connect_leave(move |_| a.set_visible(false));
        root.add_controller(motion);
        item.set_child(Some(&root));
        Self {
            root,
            check,
            image,
            keys,
            actions,
            badge,
            title,
            detail,
            star,
            delete,
            item: item.downgrade(),
        }
    }

    pub fn bind(&self, view: &View, index: usize) {
        let rows = view.rows.borrow();
        let Some(row) = rows.items.get(index) else {
            return;
        };
        let checked = view.checked.borrow().contains(&row.item_id);
        self.check.set_active(checked);
        let file = row.kind == HistoryKind::File;
        let (title, detail, meta) = row_text(row, if view.grid.get() { 22 } else { 54 });
        self.title.set_ellipsize(if file {
            EllipsizeMode::Middle
        } else {
            EllipsizeMode::End
        });
        self.title.set_text(&title);
        self.detail.set_text(&detail);
        self.badge.set_text(&meta);
        self.star.set_icon_name(if row.starred {
            "starred-symbolic"
        } else {
            "non-starred-symbolic"
        });
        self.star.set_tooltip_text(Some(if row.starred {
            "取消星标"
        } else {
            "星标"
        }));
        self.delete.set_icon_name(if row.deleted {
            "edit-undo-symbolic"
        } else {
            "user-trash-symbolic"
        });
        self.delete.set_tooltip_text(Some(if row.deleted {
            "恢复"
        } else {
            "移入回收站"
        }));
        self.image.clear();
        self.image.set_visible(row.kind == HistoryKind::Image);
        if row.kind == HistoryKind::Image {
            let path = view.images.borrow().get(&row.item_id).cloned();
            if let Some(path) = path {
                if let Ok(texture) = gdk::Texture::from_filename(path) {
                    self.image.set_paintable(Some(&texture));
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
    }
}
