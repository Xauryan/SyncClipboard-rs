import Gio from 'gi://Gio';
import GLib from 'gi://GLib';
import Meta from 'gi://Meta';
import St from 'gi://St';
import {Extension} from 'resource:///org/gnome/shell/extensions/extension.js';

const name = 'org.syncclipboard.GnomeBridge';
const path = '/org/syncclipboard/GnomeBridge';
const xml = `<node><interface name="${name}">
    <signal name="Changed"/>
    <method name="ReadText"><arg direction="out" type="s"/></method>
    <method name="WriteText"><arg direction="in" type="s"/></method>
</interface></node>`;
const type = Meta.SelectionType.SELECTION_CLIPBOARD;
const maxBytes = 4 * 1024 * 1024;

export default class GnomeBridge extends Extension {
    enable() {
        this._selection = global.display.get_selection();
        this._clipboard = St.Clipboard.get_default();
        this._bridge = Gio.DBusExportedObject.wrapJSObject(xml, this);
        this._bridge.export(Gio.DBus.session, path);
        this._watch = Gio.bus_watch_name_on_connection(Gio.DBus.session,
            'org.syncclipboard.GnomeClient', Gio.BusNameWatcherFlags.NONE,
            (_bus, _name, owner) => { this._client = owner; },
            () => { this._client = null; });
        this._owner = Gio.bus_own_name_on_connection(Gio.DBus.session, name,
            Gio.BusNameOwnerFlags.NONE, null, null);
        this._changed = this._selection.connect('owner-changed', (_sel, which) => {
            if (which === type && this._client)
                this._bridge.emit_signal('Changed', null);
        });
    }

    _allowed(invocation) {
        if (this._client && invocation.get_sender() === this._client)
            return true;
        invocation.return_dbus_error(`${name}.Denied`, 'Unknown clipboard client');
        return false;
    }

    ReadTextAsync(_args, invocation) {
        if (!this._allowed(invocation))
            return;
        const reply = text => invocation.return_value(new GLib.Variant('(s)', [text]));
        if (this._selection.get_mimetypes(type)?.includes('x-kde-passwordManagerHint')) {
            reply('');
            return;
        }
        this._clipboard.get_text(St.ClipboardType.CLIPBOARD, (_clipboard, text) => {
            reply(text && new TextEncoder().encode(text).length <= maxBytes ? text : '');
        });
    }

    WriteTextAsync([text], invocation) {
        if (!this._allowed(invocation))
            return;
        if (new TextEncoder().encode(text).length > maxBytes) {
            invocation.return_dbus_error(`${name}.Limit`, 'Text too large');
            return;
        }
        this._clipboard.set_text(St.ClipboardType.CLIPBOARD, text);
        invocation.return_value(null);
    }

    disable() {
        this._selection.disconnect(this._changed);
        Gio.bus_unown_name(this._owner);
        Gio.bus_unwatch_name(this._watch);
        this._bridge.unexport();
        this._bridge = this._selection = this._clipboard = this._client = null;
    }
}
