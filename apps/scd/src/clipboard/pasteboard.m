// All pasteboard and notification operations run on the main event loop.
// The menu app owns keyboard events and windows.
#import <AppKit/AppKit.h>
#include <limits.h>
#include <stdbool.h>
#include <string.h>

typedef bool (*Sink)(int, const void *, size_t);
static Sink sink;
static NSInteger observed;
static NSTimer *timer;
static BOOL locked, sleeping, inactive;
static double delay;

static void schedule(double seconds);
static void sample(void) {
    @autoreleasepool {
        if (locked || sleeping || inactive) return;
        NSPasteboard *board = NSPasteboard.generalPasteboard;
        NSInteger change = board.changeCount;
        if (change == observed) {
            schedule(MIN(2, delay * 1.5));
            return;
        }
        schedule(0.12);
        // Query the daemon before reading data. Forget changes from the
        // paused interval instead of replaying them on the next sample.
        if (!sink(8, NULL, 0)) {
            observed = change;
            return;
        }
        NSArray *available = board.types;
        if (!available) return;
        if ([available containsObject:@"org.nspasteboard.ConcealedType"] ||
            [available containsObject:@"org.nspasteboard.TransientType"]) {
            observed = change;
            return;
        }
        if ([available containsObject:NSPasteboardTypeFileURL]) {
            NSArray *items = board.pasteboardItems;
            if (items.count != 1) { observed = change; return; }
            NSString *value = [items.firstObject stringForType:NSPasteboardTypeFileURL];
            NSURL *url = value ? [NSURL URLWithString:value] : nil;
            if (!url.isFileURL || (url.host.length && ![url.host isEqualToString:@"localhost"])) {
                observed = change;
                return;
            }
            NSURL *fileURL = url.filePathURL;
            char buf[PATH_MAX];
            if (!fileURL || ![fileURL getFileSystemRepresentation:buf maxLength:sizeof(buf)]) {
                observed = change;
                return;
            }
            if (board.changeCount == change && sink(9, buf, strlen(buf))) observed = change;
            return;
        }
        NSArray *types = @[NSPasteboardTypePNG, @"public.jpeg", @"com.compuserve.gif",
                           @"org.webmproject.webp", NSPasteboardTypeTIFF, NSPasteboardTypeString];
        NSString *type = [board availableTypeFromArray:types];
        if (!type) {
            observed = change;
            return;
        }
        NSData *data = [type isEqual:NSPasteboardTypeString]
            ? [[board stringForType:type] dataUsingEncoding:NSUTF8StringEncoding]
            : [board dataForType:type];
        if (!data || board.changeCount != change) return;
        if (!data.length || sink((int)[types indexOfObject:type], data.bytes, data.length))
            observed = change;
    }
}

static void schedule(double seconds) {
    [timer invalidate];
    delay = seconds;
    timer = [NSTimer scheduledTimerWithTimeInterval:seconds repeats:NO block:^(NSTimer *t) {
        (void)t;
        sample();
    }];
    timer.tolerance = seconds / 5;
}

void sc_mac_loop(void) {
    @autoreleasepool {
        if (!NSApplicationLoad()) {
            NSLog(@"SyncClipboard could not initialize AppKit");
            return;
        }
        [NSRunLoop.currentRunLoop addPort:[NSPort port] forMode:NSDefaultRunLoopMode];
        CFRunLoopRun();
    }
}

void sc_mac_install(Sink callback) {
    dispatch_async(dispatch_get_main_queue(), ^{
        sink = callback;
        observed = NSPasteboard.generalPasteboard.changeCount;
        NSNotificationCenter *workspace = NSWorkspace.sharedWorkspace.notificationCenter;
        NSDistributedNotificationCenter *system = NSDistributedNotificationCenter.defaultCenter;
        void (^pause)(NSNotification *) = ^(NSNotification *note) {
            if ([note.name isEqual:NSWorkspaceWillSleepNotification]) sleeping = YES;
            else if ([note.name isEqual:NSWorkspaceSessionDidResignActiveNotification]) inactive = YES;
            else locked = YES;
            [timer invalidate];
        };
        void (^resume)(NSNotification *) = ^(NSNotification *note) {
            if ([note.name isEqual:NSWorkspaceDidWakeNotification]) sleeping = NO;
            else if ([note.name isEqual:NSWorkspaceSessionDidBecomeActiveNotification]) inactive = NO;
            else locked = NO;
            if (locked || sleeping || inactive) return;
            sink(7, NULL, 0);
            sample();
        };
        for (NSString *name in @[NSWorkspaceWillSleepNotification, NSWorkspaceSessionDidResignActiveNotification])
            [workspace addObserverForName:name object:nil queue:NSOperationQueue.mainQueue usingBlock:pause];
        for (NSString *name in @[NSWorkspaceDidWakeNotification, NSWorkspaceSessionDidBecomeActiveNotification])
            [workspace addObserverForName:name object:nil queue:NSOperationQueue.mainQueue usingBlock:resume];
        [system addObserverForName:@"com.apple.screenIsLocked" object:nil queue:NSOperationQueue.mainQueue usingBlock:pause];
        [system addObserverForName:@"com.apple.screenIsUnlocked" object:nil queue:NSOperationQueue.mainQueue usingBlock:resume];
        [workspace addObserverForName:NSWorkspaceDidActivateApplicationNotification object:nil
            queue:NSOperationQueue.mainQueue usingBlock:^(NSNotification *note) {
                (void)note;
                if (!locked) { delay = 0.08; sample(); }
            }];
        schedule(0.12);
    });
}

void sc_mac_write(int kind, const void *bytes, size_t len, const void *html, size_t htmlLen, const void *write) {
    @autoreleasepool {
        NSData *data = [NSData dataWithBytes:bytes length:len];
        NSData *markup = htmlLen ? [NSData dataWithBytes:html length:htmlLen] : nil;
        // The daemon calls from its worker thread. Verify both the session
        // and the native change counter on the main thread at publication.
        dispatch_sync(dispatch_get_main_queue(), ^{
            NSPasteboard *board = NSPasteboard.generalPasteboard;
            if (!sink(10, write, 0)) return;
            if (kind == 9) {
                if (board.changeCount != observed) return;
                NSString *path = [NSFileManager.defaultManager stringWithFileSystemRepresentation:data.bytes length:data.length];
                if (!path) return;
                NSURL *url = [NSURL fileURLWithPath:path];
                if (board.changeCount != observed || !sink(10, write, 0)) return;
                NSInteger change = [board clearContents];
                if ([board writeObjects:@[url]] && board.changeCount == change) observed = change;
                return;
            }
            NSArray *types = @[NSPasteboardTypePNG, @"public.jpeg", @"com.compuserve.gif",
                               @"org.webmproject.webp", NSPasteboardTypeTIFF, NSPasteboardTypeString];
            NSInteger change = [board clearContents];
            if (kind == 6 && ![board setData:[NSData data] forType:@"org.nspasteboard.ConcealedType"]) {
                NSLog(@"SyncClipboard could not mark sensitive text");
                return;
            }
            if (![board setData:data forType:types[kind == 6 ? 5 : kind]]) {
                NSLog(@"SyncClipboard pasteboard write failed");
                return;
            }
            if (markup && ![board setData:markup forType:NSPasteboardTypeHTML])
                NSLog(@"SyncClipboard could not add HTML to pasteboard");
            // A newer owner may already have replaced our data.
            if (board.changeCount == change) observed = change;
        });
    }
}
