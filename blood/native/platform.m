#import <AppKit/AppKit.h>
#import <QuartzCore/QuartzCore.h>
#import <WebKit/WebKit.h>
#import <UserNotifications/UserNotifications.h>
#import <QuickLookUI/QuickLookUI.h>
#include <errno.h>
#include <fcntl.h>
#include <limits.h>
#include <stdint.h>
#include <stdlib.h>
#include <sys/stat.h>
#include <unistd.h>

// Keep these values aligned with the Blood event decoder and fixture scripts.
typedef NS_ENUM(int32_t, MailEvent) {
    MailQuit = -1,
    MailIdle = 0,
    MailKey = 1,
    MailOpenRow = 2,
    MailSubmit = 3,
    MailAction = 4,
    MailResize = 5,
    MailEdit = 7,
    MailFocus = 8,
    MailAttachments = 9,
    MailRepeat = 10,
    MailEditFailed = 11,
    MailSearch = 12,
    MailScroll = 13,
};

int32_t rmail_ui_key_kind(bool repeat) { return repeat ? MailRepeat : MailKey; }

@interface MailCanvas : NSView
@end
@implementation MailCanvas
- (BOOL)isFlipped { return YES; }
@end

@interface MailRow : MailCanvas
@property NSMutableArray<NSTextField *> *labels;
@property NSUInteger nextLabel;
@property MailCanvas *badge;
@property CAGradientLayer *gradient;
@property NSTextField *initials;
@property NSButton *hit;
@end
@implementation MailRow
@end

@interface MailWindow : NSResponder <NSWindowDelegate, WKNavigationDelegate, NSTextFieldDelegate, NSTextViewDelegate, QLPreviewPanelDataSource>
@property NSWindow *window;
@property MailCanvas *canvas;
@property WKWebView *reader;
@property NSString *document;
@property NSUInteger currentMessage;
@property NSMutableArray<NSArray *> *events;
@property BOOL closed;
@property NSMutableDictionary<NSString *, NSTask *> *workers;
@property NSMutableDictionary<NSString *, NSTask *> *searches;
@property NSMutableDictionary<NSString *, NSString *> *stamps;
@property NSURL *preview;
@property NSString *filter;
@property NSPoint listOffset;
@property NSScrollView *listScroll;
@property NSDictionary *listContent;
@property NSMutableDictionary<NSNumber *, NSView *> *mailRows;
@property NSMutableSet<NSNumber *> *markedRows;
@property NSColor *selectionAccent;
@property NSTextField *positionLabel;
@property NSTextField *noticeLabel;
@property NSTextField *pendingLabel;
@property CGFloat firstRow;
@property CGFloat lastRow;
@property CGFloat rowHeight;
@property NSUInteger totalRows;
@property BOOL updatingList;
@property NSUInteger previousSelection;
@property MailCanvas *composer;
@property NSString *composerID;
@property NSMutableDictionary<NSString *, NSTextField *> *fields;
@property NSTextView *body;
@property NSTextView *signatureEditor;
@property NSTextField *overlayInput;
@property NSString *overlayName;
@property NSScrollView *overlayScroll;
@property BOOL resetOverlayInput;
@property NSScrollView *settingsSignatureScroll;
@property NSString *settingsSignatureOwner;
@property NSInteger settingsFocus;
@property NSValue *settingsListFrame;
@property NSDictionary *settingsListing;
@property NSPoint settingsListOffset;
@property (weak) NSResponder *settingsPreviousResponder;
@property NSString *focusedField;
@property BOOL normalBody;
@property BOOL updatingForm;
@end

static MailWindow *active;

static NSUInteger byte_offset(NSString *text, NSUInteger offset) {
    return [[text substringToIndex:MIN(text.length, offset)] lengthOfBytesUsingEncoding:NSUTF8StringEncoding];
}

static NSUInteger character_offset(NSString *text, NSUInteger offset) {
    NSData *utf8 = [text dataUsingEncoding:NSUTF8StringEncoding];
    NSUInteger length = MIN(utf8.length, offset);
    NSString *prefix = [[NSString alloc] initWithBytes:utf8.bytes length:length encoding:NSUTF8StringEncoding];
    return prefix.length;
}

@implementation MailWindow
- (BOOL)acceptsPreviewPanelControl:(QLPreviewPanel *)panel { return self.preview != nil; }
- (void)beginPreviewPanelControl:(QLPreviewPanel *)panel { panel.dataSource = self; }
- (void)endPreviewPanelControl:(QLPreviewPanel *)panel { panel.dataSource = nil; }
- (NSInteger)numberOfPreviewItemsInPreviewPanel:(QLPreviewPanel *)panel { return self.preview ? 1 : 0; }
- (id<QLPreviewItem>)previewPanel:(QLPreviewPanel *)panel previewItemAtIndex:(NSInteger)index { return self.preview; }
- (void)listDidScroll:(NSNotification *)note {
    if (self.updatingList || note.object != self.listScroll.contentView || !self.totalRows) return;
    CGFloat y = NSMinY(self.listScroll.contentView.bounds);
    CGFloat bottom = NSMaxY(self.listScroll.contentView.bounds);
    if ((self.firstRow == 0 || y > self.firstRow + self.rowHeight * 4) &&
        (self.lastRow >= NSHeight(self.listScroll.documentView.bounds) || bottom < self.lastRow - self.rowHeight * 4)) return;
    NSUInteger offset = (NSUInteger)MAX(0, y);
    [self.events addObject:@[@(MailScroll), [@(offset) stringValue]]];
}
- (BOOL)windowShouldClose:(NSWindow *)window {
    [self.events addObject:@[@(MailAction), @"quit"]];
    return NO;
}
- (void)windowWillClose:(NSNotification *)note { self.closed = YES; }
- (void)windowDidResize:(NSNotification *)note { [self.events addObject:@[@(MailResize), @""]]; }
- (void)selectRow:(NSButton *)sender {
    [self.events addObject:@[@(MailOpenRow), sender.identifier ?: @""]];
}
- (void)action:(NSButton *)sender {
    NSString *command = sender.identifier ?: @"";
    if ([command isEqualToString:@"settings/clear"]) self.resetOverlayInput = YES;
    if (self.settingsSignatureScroll && ([command isEqualToString:@"settings/save"] ||
        [command isEqualToString:@"settings/focus/0"] || [command isEqualToString:@"settings/focus/4"])) {
        [self.events addObject:@[@(MailSubmit), self.signatureEditor.string ?: @""]];
    }
    [self.events addObject:@[@(MailAction), command]];
}
- (void)submit:(NSTextField *)sender {
    self.resetOverlayInput = YES;
    [self.events addObject:@[@(MailSubmit), sender.stringValue]];
}
- (void)editorEvent:(MailEvent)kind field:(NSString *)field editor:(NSTextView *)editor {
    if (self.updatingForm || !field.length || !editor) return;
    if (kind == MailFocus && !self.composer) return;
    NSString *value = editor.string ?: @"";
    NSRange selection = editor.selectedRange;
    NSUInteger start = byte_offset(value, selection.location);
    NSUInteger end = byte_offset(value, NSMaxRange(selection));
    NSDictionary *event = @{@"field": field, @"value": kind == MailEdit ? value : @"", @"start": @(start), @"end": @(end)};
    NSData *data = [NSJSONSerialization dataWithJSONObject:event options:0 error:nil];
    NSString *json = [[NSString alloc] initWithData:data encoding:NSUTF8StringEncoding];
    if (json.length) [self.events addObject:@[@(kind), json]];
    else if (kind == MailEdit) [self.events addObject:@[@(MailEditFailed), @""]];
}
- (void)controlTextDidBeginEditing:(NSNotification *)note {
    NSTextField *field = note.object;
    [self editorEvent:MailFocus field:field.identifier editor:(NSTextView *)field.currentEditor];
}
- (void)controlTextDidChange:(NSNotification *)note {
    NSTextField *field = note.object;
    [self editorEvent:MailEdit field:field.identifier editor:(NSTextView *)field.currentEditor];
}
- (void)textDidBeginEditing:(NSNotification *)note {
    [self editorEvent:MailFocus field:@"Body" editor:self.body];
}
- (void)textDidChange:(NSNotification *)note {
    [self editorEvent:MailEdit field:@"Body" editor:self.body];
}
- (void)textViewDidChangeSelection:(NSNotification *)note {
    if (note.object == self.body && note.object == self.window.firstResponder) {
        [self editorEvent:MailFocus field:@"Body" editor:self.body];
    }
}
- (void)webView:(WKWebView *)webView decidePolicyForNavigationAction:(WKNavigationAction *)action
    decisionHandler:(void (^)(WKNavigationActionPolicy))handler {
    NSString *url = action.request.URL.absoluteString;
    BOOL blank = [url isEqualToString:@"about:blank"];
    handler(blank ? WKNavigationActionPolicyAllow : WKNavigationActionPolicyCancel);
    if (!blank && action.navigationType == WKNavigationTypeLinkActivated && [url hasPrefix:@"rm-link:"]) {
        [self.events addObject:@[@(MailAction), [@"open_link/" stringByAppendingString:url]]];
    }
}
@end

static NSString *utf8(const uint8_t *bytes, size_t count) {
    return [[NSString alloc] initWithBytes:bytes length:count encoding:NSUTF8StringEncoding];
}

static BOOL is_temp_path(const char *canonical) {
    NSString *resolved = [NSFileManager.defaultManager stringWithFileSystemRepresentation:canonical
        length:strlen(canonical)];
    NSString *userTemp = [NSTemporaryDirectory() stringByResolvingSymlinksInPath];
    return [resolved hasPrefix:@"/private/tmp/"] || (userTemp.length &&
        [resolved hasPrefix:[userTemp stringByAppendingString:@"/"]]);
}

bool rmail_fixture_path_ok(const uint8_t *bytes, size_t count) {
    @autoreleasepool {
        if (!count || memchr(bytes, 0, count)) return false;
        NSString *path = utf8(bytes, count);
        if (!path.isAbsolutePath) return false;
        char canonical[PATH_MAX];
        if (!realpath(path.fileSystemRepresentation, canonical)) return false;
        struct stat info;
        return is_temp_path(canonical) && stat(canonical, &info) == 0 && S_ISREG(info.st_mode);
    }
}

int32_t rmail_tree_write(const uint8_t *path_bytes, size_t path_len, const uint8_t *data, size_t length) {
    @autoreleasepool {
        if (!path_len || memchr(path_bytes, 0, path_len)) return 1;
        NSString *path = utf8(path_bytes, path_len);
        if (!path.isAbsolutePath) return 1;
        char canonical[PATH_MAX];
        if (!realpath(path.stringByDeletingLastPathComponent.fileSystemRepresentation, canonical)) return 1;
        if (!is_temp_path(canonical)) return 1;
        int dir = open(canonical, O_RDONLY | O_DIRECTORY | O_CLOEXEC);
        if (dir < 0) return 1;
        const char *name = path.lastPathComponent.fileSystemRepresentation;
        int fd = openat(dir, name, O_WRONLY | O_CREAT | O_EXCL | O_NOFOLLOW | O_CLOEXEC, 0600);
        if (fd < 0) { close(dir); return 1; }
        size_t offset = 0;
        while (offset < length) {
            ssize_t count = write(fd, data + offset, length - offset);
            if (count < 0 && errno == EINTR) continue;
            if (count <= 0) break;
            offset += (size_t)count;
        }
        int failed = close(fd) != 0 || offset != length;
        if (failed) unlinkat(dir, name, 0);
        close(dir);
        return failed;
    }
}

static NSString *key_notation(NSEvent *event) {
    NSString *name = nil;
    switch (event.keyCode) {
        case 36: case 76: name = @"CR"; break;
        case 48: name = @"Tab"; break;
        case 49: name = @"Space"; break;
        case 51: name = @"BS"; break;
        case 53: name = @"Esc"; break;
        case 115: name = @"Home"; break;
        case 116: name = @"PageUp"; break;
        case 117: name = @"Del"; break;
        case 119: name = @"End"; break;
        case 121: name = @"PageDown"; break;
        case 123: name = @"Left"; break;
        case 124: name = @"Right"; break;
        case 125: name = @"Down"; break;
        case 126: name = @"Up"; break;
        case 122: name = @"F1"; break;
        case 120: name = @"F2"; break;
        case 99: name = @"F3"; break;
        case 118: name = @"F4"; break;
        case 96: name = @"F5"; break;
        case 97: name = @"F6"; break;
        case 98: name = @"F7"; break;
        case 100: name = @"F8"; break;
        case 101: name = @"F9"; break;
        case 109: name = @"F10"; break;
        case 103: name = @"F11"; break;
        case 111: name = @"F12"; break;
        case 105: case 107: case 113: case 106: case 64: case 79: case 80: case 90: return nil;
    }
    NSEventModifierFlags flags = event.modifierFlags;
    BOOL command = (flags & NSEventModifierFlagCommand) != 0;
    BOOL control = (flags & NSEventModifierFlagControl) != 0;
    BOOL option = (flags & NSEventModifierFlagOption) != 0;
    BOOL shift = (flags & NSEventModifierFlagShift) != 0;
    NSString *unmodified = event.charactersIgnoringModifiers ?: @"";
    NSString *typed = event.characters ?: @"";
    NSCharacterSet *asciiAlphaNumeric = [NSCharacterSet characterSetWithCharactersInString:
        @"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789"];
    BOOL optionChord = option && (name || (typed.length == 1 &&
        [typed rangeOfCharacterFromSet:asciiAlphaNumeric].location != NSNotFound));
    if (!name && !command && !control && !optionChord) {
        NSString *text = typed;
        if ([text isEqualToString:@"<"]) return @"<lt>";
        if ([text isEqualToString:@">"]) return @"<gt>";
        return text;
    }
    if (!name) name = unmodified.lowercaseString;
    return [NSString stringWithFormat:@"<%@%@%@%@%@>", command ? @"D-" : @"", control ? @"C-" : @"",
        optionChord ? @"A-" : @"", shift ? @"S-" : @"", name];
}

int32_t rmail_ui_open(void) {
    @autoreleasepool {
        if (active.window && !active.closed) return 0;
        [NSApplication sharedApplication];
        [NSApp setActivationPolicy:NSApplicationActivationPolicyRegular];
        [NSApp finishLaunching];
        active = [MailWindow new];
        active.events = [NSMutableArray array];
        active.workers = [NSMutableDictionary dictionary];
        active.searches = [NSMutableDictionary dictionary];
        active.stamps = [NSMutableDictionary dictionary];
        NSWindowStyleMask style = NSWindowStyleMaskTitled | NSWindowStyleMaskClosable |
            NSWindowStyleMaskMiniaturizable | NSWindowStyleMaskResizable | NSWindowStyleMaskFullSizeContentView;
        active.window = [[NSWindow alloc] initWithContentRect:NSMakeRect(0, 0, 1180, 720)
            styleMask:style backing:NSBackingStoreBuffered defer:NO];
        active.window.delegate = active;
        active.window.nextResponder = active;
        active.nextResponder = NSApp;
        active.window.title = @"Bloodmail";
        active.window.titleVisibility = NSWindowTitleHidden;
        active.window.titlebarAppearsTransparent = YES;
        active.window.minSize = NSMakeSize(400, 300);
        active.canvas = [[MailCanvas alloc] initWithFrame:active.window.contentView.bounds];
        active.canvas.wantsLayer = YES;
        active.window.contentView = active.canvas;
        [active.window center];
        [active.window makeKeyAndOrderFront:nil];
        return 0;
    }
}

int32_t rmail_ui_event(uint8_t *out, size_t capacity) {
    @autoreleasepool {
        if (active.closed) return MailQuit;
        if (active.events.count == 0) {
            NSEvent *event = [NSApp nextEventMatchingMask:NSEventMaskAny
                untilDate:[NSDate dateWithTimeIntervalSinceNow:.05] inMode:NSDefaultRunLoopMode dequeue:YES];
            if (event && event.type == NSEventTypeKeyDown && !active.window.attachedSheet && event.window == active.window) {
                NSString *key = key_notation(event);
                BOOL editing = [active.window.firstResponder isKindOfClass:NSTextView.class];
                BOOL formKey = active.composer && ([key isEqualToString:@"<Tab>"] || [key isEqualToString:@"<S-Tab>"] ||
                    [key isEqualToString:@"<C-[>"] || [key isEqualToString:@"<D-S-a>"] ||
                    [key isEqualToString:@"<D-b>"] || [key isEqualToString:@"<D-i>"] ||
                    [key isEqualToString:@"<D-u>"] || [key isEqualToString:@"<D-\\>"] ||
                    [key isEqualToString:@"<D-s>"] || [key isEqualToString:@"<D-z>"] ||
                    [key isEqualToString:@"<D-S-z>"]);
                BOOL settingsEditor = active.settingsSignatureScroll != nil;
                BOOL tab = [key isEqualToString:@"<Tab>"] || [key isEqualToString:@"<S-Tab>"];
                BOOL apply = [key isEqualToString:@"<D-CR>"];
                if (settingsEditor && (tab || (apply && !event.isARepeat))) {
                    [active.events addObject:@[@(MailSubmit), active.signatureEditor.string ?: @""]];
                }
                BOOL capture = !editing || formKey || (settingsEditor && tab) || [key isEqualToString:@"<Esc>"] || apply ||
                    (active.normalBody && active.window.firstResponder == active.body);
                if (event.isARepeat && ([key isEqualToString:@"<D-w>"] || [key isEqualToString:@"<D-q>"])) return MailIdle;
                if ([key isEqualToString:@"<D-w>"]) [active.window performClose:nil];
                else if ([key isEqualToString:@"<D-q>"])
                    [active.events addObject:@[@(MailAction), @"quit"]];
                else if (capture && key.length) [active.events addObject:@[@(rmail_ui_key_kind(event.isARepeat)), key]];
                else [NSApp sendEvent:event];
            } else if (event) {
                [NSApp sendEvent:event];
            }
        }
        if (active.events.count == 0) {
            [NSApp updateWindows];
            return MailIdle;
        }
        NSArray *event = active.events.firstObject;
        NSData *bytes = [event[1] dataUsingEncoding:NSUTF8StringEncoding];
        if (bytes.length >= capacity) {
            if (bytes.length > INT32_MAX - 2) {
                [active.events removeObjectAtIndex:0];
                return MailEditFailed;
            }
            return -(int32_t)bytes.length - 2;
        }
        [active.events removeObjectAtIndex:0];
        if (bytes.length) memcpy(out, bytes.bytes, bytes.length);
        out[bytes.length] = 0;
        return [event[0] intValue];
    }
}

static NSTextField *label(NSView *view, NSString *text, NSRect bounds, CGFloat size,
    NSFontWeight weight, NSColor *color) {
    NSTextField *field = [NSTextField labelWithString:text ?: @""];
    field.frame = bounds;
    field.lineBreakMode = NSLineBreakByTruncatingTail;
    field.font = [NSFont systemFontOfSize:size weight:weight];
    field.textColor = color;
    [view addSubview:field];
    return field;
}

static void button(NSView *view, NSString *text, NSString *identifier, NSRect bounds) {
    NSButton *control = [NSButton buttonWithTitle:text target:active action:@selector(action:)];
    control.bezelStyle = NSBezelStyleRounded;
    control.identifier = identifier;
    control.frame = bounds;
    [view addSubview:control];
}

static NSColor *rgb(uint32_t value) {
    return [NSColor colorWithSRGBRed:((value >> 16) & 255) / 255.0
        green:((value >> 8) & 255) / 255.0 blue:(value & 255) / 255.0 alpha:1];
}

static NSColor *accent_color(NSString *name, BOOL dark) {
    if ([name isEqualToString:@"jade"]) return rgb(dark ? 0x5fdbc2 : 0x00715e);
    if ([name isEqualToString:@"rose"]) return rgb(dark ? 0xff94be : 0xb62b62);
    if ([name isEqualToString:@"ocean"]) return rgb(dark ? 0x76c7ff : 0x0966ae);
    return rgb(dark ? 0xafa8ff : 0x5146ce);
}

@interface MailSettingsSurface : MailCanvas
@property NSColor *fillColor;
@property NSColor *borderColor;
@property CGFloat radius;
@property CGFloat borderWidth;
@end

static void settings_shape(NSRect rect, CGFloat radius, NSColor *fill, NSColor *border, CGFloat lineWidth) {
    NSBezierPath *path = [NSBezierPath bezierPathWithRoundedRect:rect xRadius:radius yRadius:radius];
    if (fill) {
        [fill setFill];
        [path fill];
    }
    if (border && lineWidth > 0) {
        CGFloat inset = lineWidth / 2;
        path = [NSBezierPath bezierPathWithRoundedRect:NSInsetRect(rect, inset, inset)
            xRadius:radius - inset yRadius:radius - inset];
        path.lineWidth = lineWidth;
        [border setStroke];
        [path stroke];
    }
}

@implementation MailSettingsSurface
- (void)drawRect:(NSRect)dirty {
    settings_shape(self.bounds, self.radius, self.fillColor, self.borderColor, self.borderWidth);
}
@end

@interface MailSettingsScrim : MailSettingsSurface
@end
@implementation MailSettingsScrim
- (BOOL)acceptsFirstResponder { return YES; }
- (void)mouseDown:(NSEvent *)event {}
- (void)rightMouseDown:(NSEvent *)event {}
- (void)otherMouseDown:(NSEvent *)event {}
- (void)scrollWheel:(NSEvent *)event {}
@end

@interface MailSettingsButton : NSButton
@property NSColor *ink;
@property NSColor *fillColor;
@property NSColor *borderColor;
@property NSColor *dotColor;
@property NSColor *shortcutColor;
@property NSColor *sliderColor;
@property CGFloat borderWidth;
@property NSTrackingArea *tracking;
@property BOOL hovered;
@end

static NSDictionary *settings_attributes(NSFont *font, NSColor *ink) {
    return @{NSFontAttributeName:font, NSForegroundColorAttributeName:ink};
}

static void settings_sliders(NSPoint origin, NSColor *ink) {
    [ink setStroke];
    NSBezierPath *lines = [NSBezierPath bezierPath];
    lines.lineWidth = 4.0 / 3;
    lines.lineCapStyle = NSLineCapStyleRound;
    const CGFloat segments[][3] = {{3, 6, 7}, {12, 21, 7}, {3, 12, 17}, {18, 21, 17}};
    for (NSUInteger i = 0; i < 4; i++) {
        CGFloat y = origin.y + segments[i][2] * 2 / 3;
        [lines moveToPoint:NSMakePoint(origin.x + segments[i][0] * 2 / 3, y)];
        [lines lineToPoint:NSMakePoint(origin.x + segments[i][1] * 2 / 3, y)];
    }
    [lines stroke];
    for (NSUInteger i = 0; i < 2; i++) {
        NSBezierPath *circle = [NSBezierPath bezierPathWithOvalInRect:
            NSMakeRect(origin.x + 4 + 4 * i, origin.y + (4 + 10 * i) * 2 / 3.0, 4, 4)];
        circle.lineWidth = lines.lineWidth;
        [circle stroke];
    }
}

@implementation MailSettingsButton
- (BOOL)isFlipped { return YES; }
- (BOOL)acceptsFirstResponder { return NO; }
- (void)updateTrackingAreas {
    [super updateTrackingAreas];
    if (self.tracking) [self removeTrackingArea:self.tracking];
    self.tracking = [[NSTrackingArea alloc] initWithRect:NSZeroRect
        options:NSTrackingMouseEnteredAndExited | NSTrackingActiveInKeyWindow | NSTrackingInVisibleRect
        owner:self userInfo:nil];
    [self addTrackingArea:self.tracking];
}
- (void)mouseEntered:(NSEvent *)event { self.hovered = YES; self.needsDisplay = YES; }
- (void)mouseExited:(NSEvent *)event { self.hovered = NO; self.needsDisplay = YES; }
- (void)resetCursorRects { [self addCursorRect:self.bounds cursor:NSCursor.pointingHandCursor]; }
- (void)drawRect:(NSRect)dirty {
    settings_shape(self.bounds, 8, self.fillColor, self.borderColor, self.borderWidth);
    if (self.hovered || self.highlighted) {
        settings_shape(self.bounds, 8, [self.ink colorWithAlphaComponent:self.highlighted ? .13 : .08], nil, 0);
    }
    NSDictionary *attrs = settings_attributes(self.font, self.ink);
    NSSize size = [self.title sizeWithAttributes:attrs];
    CGFloat y = (NSHeight(self.bounds) - size.height) / 2;
    if (self.sliderColor) {
        settings_sliders(NSMakePoint(10, (NSHeight(self.bounds) - 16) / 2), self.sliderColor);
        if (self.title.length) {
            [self.title drawAtPoint:NSMakePoint(32, y) withAttributes:attrs];
            [@"⌘," drawAtPoint:NSMakePoint(38 + size.width, y)
                withAttributes:settings_attributes(self.font, self.shortcutColor)];
        }
        return;
    }
    CGFloat extra = self.dotColor ? 16 : 0;
    CGFloat x = (NSWidth(self.bounds) - size.width - extra) / 2;
    [self.title drawAtPoint:NSMakePoint(x, y) withAttributes:attrs];
    if (self.dotColor)
        settings_shape(NSMakeRect(x + size.width + 6, (NSHeight(self.bounds) - 10) / 2, 10, 10),
            5, self.dotColor, nil, 0);
}
@end

@interface MailSettingsText : MailCanvas
@property NSArray<NSString *> *lines;
@property NSDictionary *attributes;
@property CGFloat lineHeight;
@end
@implementation MailSettingsText
- (void)drawRect:(NSRect)dirty {
    CGFloat y = 0;
    for (NSString *line in self.lines) {
        NSSize size = [line sizeWithAttributes:self.attributes];
        CGFloat top = y + (self.lineHeight - size.height) / 2;
        if (size.width <= NSWidth(self.bounds)) {
            [line drawAtPoint:NSMakePoint(0, top) withAttributes:self.attributes];
        } else {
            [line drawWithRect:NSMakeRect(0, top, NSWidth(self.bounds), size.height)
                options:NSStringDrawingUsesLineFragmentOrigin | NSStringDrawingTruncatesLastVisibleLine
                attributes:self.attributes];
        }
        y += self.lineHeight;
    }
}
@end

static NSArray<NSString *> *settings_wrap(NSString *text, CGFloat width, NSDictionary *attrs) {
    NSMutableArray *lines = [NSMutableArray array];
    NSUInteger start = 0, last = 0;
    for (NSUInteger end = 0; end <= text.length; end++) {
        if (end < text.length && [text characterAtIndex:end] != ' ') continue;
        if (end == start || (end < text.length && [text characterAtIndex:end - 1] == ' ')) continue;
        NSString *candidate = [text substringWithRange:NSMakeRange(start, end - start)];
        if ([candidate sizeWithAttributes:attrs].width > width && last > start) {
            [lines addObject:[text substringWithRange:NSMakeRange(start, last - start)]];
            start = last;
            while (start < end && [text characterAtIndex:start] == ' ') start++;
        }
        last = end;
    }
    if (start < text.length) [lines addObject:[text substringFromIndex:start]];
    return lines;
}

static CGFloat settings_text(NSView *view, NSString *text, NSString *identifier,
    NSRect rect, CGFloat size, NSFontWeight weight, NSColor *ink, BOOL wrap) {
    MailSettingsText *label = [[MailSettingsText alloc] initWithFrame:rect];
    label.attributes = settings_attributes([NSFont systemFontOfSize:size weight:weight], ink);
    label.lines = wrap ? settings_wrap(text, rect.size.width, label.attributes) : @[text];
    label.lineHeight = size * 1.25;
    CGFloat h = label.lineHeight * label.lines.count;
    label.frame = NSMakeRect(rect.origin.x, rect.origin.y, rect.size.width, h);
    label.identifier = identifier;
    [label setAccessibilityElement:YES];
    [label setAccessibilityRole:NSAccessibilityStaticTextRole];
    [label setAccessibilityValue:text];
    [view addSubview:label];
    return h;
}

static MailSettingsSurface *settings_surface(NSView *view, NSRect bounds, CGFloat radius, NSColor *fill) {
    MailSettingsSurface *surface = [[MailSettingsSurface alloc] initWithFrame:bounds];
    surface.radius = radius;
    surface.fillColor = fill;
    [view addSubview:surface];
    return surface;
}

static MailSettingsButton *settings_button(NSView *view, NSString *title, NSString *command, NSRect bounds,
    NSColor *ink, NSColor *fill) {
    MailSettingsButton *control = [[MailSettingsButton alloc] initWithFrame:bounds];
    control.title = title;
    control.target = active;
    control.action = @selector(action:);
    control.identifier = command;
    control.bordered = NO;
    control.font = [NSFont systemFontOfSize:13 weight:NSFontWeightSemibold];
    control.ink = ink;
    control.fillColor = fill;
    [control setAccessibilityElement:YES];
    [control setAccessibilityRole:NSAccessibilityButtonRole];
    [control setAccessibilityLabel:title];
    [view addSubview:control];
    return control;
}

typedef struct {
    NSColor *background, *card, *text, *secondary, *border, *separator, *off, *accent;
} SettingsColors;

static SettingsColors settings_colors(BOOL dark, NSColor *accent) {
    return (SettingsColors){
        rgb(dark ? 0x121314 : 0xf0f1f4), rgb(dark ? 0x1c1d20 : 0xffffff),
        rgb(dark ? 0xeff0f2 : 0x1a1c1f), rgb(dark ? 0xa2a5aa : 0x606369),
        [rgb(dark ? 0xffffff : 0x000000) colorWithAlphaComponent:dark ? .05 : .10],
        [rgb(dark ? 0xffffff : 0x000000) colorWithAlphaComponent:dark ? .055 : .13],
        rgb(dark ? 0x303033 : 0xc7c7c8), accent,
    };
}

static NSString *settings_focus_action(NSUInteger focus) {
    return [NSString stringWithFormat:@"settings/focus/%lu", focus];
}

static NSString *settings_preference(NSString *key, NSString *value) {
    return [NSString stringWithFormat:@"preference/%@/%@", key, value];
}

static CGFloat settings_segments(NSView *view, CGFloat y, CGFloat width, NSArray<NSString *> *titles,
    NSArray<NSString *> *actions, NSString *label, NSUInteger selected, BOOL tab, BOOL focused, BOOL dots,
    BOOL dark, SettingsColors colors) {
    MailSettingsSurface *track = settings_surface(view, NSMakeRect(20, y, width, 40), 11, colors.background);
    [track setAccessibilityElement:YES];
    [track setAccessibilityRole:tab ? NSAccessibilityTabGroupRole : NSAccessibilityRadioGroupRole];
    [track setAccessibilityLabel:label];
    CGFloat gap = 4;
    CGFloat segmentWidth = (width - (titles.count + 1) * gap) / titles.count;
    NSUInteger i = 0;
    for (NSString *title in titles) {
        BOOL chosen = i == selected;
        MailSettingsButton *choice = settings_button(track, title, actions[i],
            NSMakeRect(gap + (segmentWidth + gap) * i, gap, segmentWidth, 32),
            chosen ? colors.accent : colors.secondary, chosen ? colors.card : colors.background);
        [choice setAccessibilityRole:NSAccessibilityRadioButtonRole];
        if (tab) [choice setAccessibilitySubrole:NSAccessibilityTabButtonSubrole];
        [choice setAccessibilitySelected:chosen];
        [choice setAccessibilityValue:@(chosen)];
        if (!tab && chosen) {
            choice.borderWidth = focused ? 1.5 : 1;
            choice.borderColor = focused ? colors.accent : colors.separator;
        }
        if (dots) choice.dotColor = accent_color(title.lowercaseString, dark);
        i++;
    }
    return y + 40;
}

static CGFloat settings_appearance(NSView *view, CGFloat y, CGFloat width, NSDictionary *model, NSInteger focus,
    BOOL dark, SettingsColors colors, NSRect *focused) {
    NSArray<NSArray<NSString *> *> *groups =
        @[@[@"System", @"Light", @"Dark"], @[@"Indigo", @"Jade", @"Rose", @"Ocean"],
          @[@"Comfortable", @"Compact"], @[@"Show", @"Hide"]];
    NSArray<NSString *> *labels = @[@"Theme", @"Accent", @"Row spacing", @"Sender avatars"];
    NSArray<NSString *> *keys = @[@"theme", @"accent", @"density", @"initials"];
    for (NSUInteger i = 0; i < groups.count; i++) {
        CGFloat top = y;
        BOOL highlighted = (NSInteger)i == focus;
        y += settings_text(view, labels[i], nil, NSMakeRect(20, y, width, 0),
            13, NSFontWeightSemibold, highlighted ? colors.accent : colors.text, NO) + 6;
        NSMutableArray<NSString *> *actions = [NSMutableArray array];
        NSUInteger selected = NSNotFound;
        for (NSString *title in groups[i]) {
            NSString *value = title.lowercaseString;
            if (i == 3) value = [value isEqualToString:@"show"] ? @"true" : @"false";
            if (i == 3 ? [model[keys[i]] boolValue] == [value isEqualToString:@"true"] :
                [model[keys[i]] isEqualToString:value]) selected = actions.count;
            [actions addObject:settings_preference(keys[i], value)];
        }
        y = settings_segments(view, y, width, groups[i], actions, labels[i], selected,
            NO, highlighted, i == 1, dark, colors);
        if (highlighted) *focused = NSMakeRect(20, top, width, y - top);
        if (i + 1 < groups.count) y += 12;
    }
    return y;
}

static CGFloat settings_mail(NSView *view, CGFloat y, CGFloat width, NSDictionary *model, NSInteger focus,
    SettingsColors colors, NSRect *focused) {
    NSArray<NSString *> *labels = @[@"New mail notifications", @"Undo send", @"Sync history", @"Default email app"];
    NSArray<NSString *> *hints = @[
        @"Show unread Inbox counts while inactive. Choose On and save to check macOS permission.",
        @"Type a delay of 0–300 seconds for new messages. Choose 0 to send immediately.",
        @"Choose 1–3650 days for the next initial or full sync after restart. Existing mail stays on disk.",
        @"Bloodmail can’t register as the default email app."
    ];
    CGFloat start = y;
    for (NSUInteger i = 0; i < labels.count; i++) {
        CGFloat top = y;
        NSInteger row = (NSInteger)i + 4;
        BOOL highlighted = row == focus;
        CGFloat rowHeight = i == 3 ? 17.5 : 38;
        CGFloat controlsWidth = i == 0 ? 87.52 : i == 3 ? 0 : 155.5;
        settings_text(view, labels[i], nil, NSMakeRect(20, y + (rowHeight - 17.5) / 2, width - controlsWidth, 0),
            14, NSFontWeightSemibold, highlighted ? colors.accent : colors.text, NO);
        if (controlsWidth > 0) {
            MailSettingsSurface *track = settings_surface(view,
                NSMakeRect(20 + width - controlsWidth, y, controlsWidth, rowHeight), 10, colors.background);
            if (highlighted) {
                track.borderColor = colors.accent;
                track.borderWidth = 1.5;
            }
            if (i == 0) {
                BOOL enabled = [model[@"notifications"] boolValue];
                [track setAccessibilityElement:YES];
                [track setAccessibilityRole:NSAccessibilityRadioGroupRole];
                [track setAccessibilityLabel:labels[i]];
                MailSettingsButton *off = settings_button(track, @"Off", @"preference/notifications/false",
                    NSMakeRect(3, 3, 39.56, 32), enabled ? colors.secondary : colors.accent,
                    enabled ? colors.background : colors.card);
                MailSettingsButton *on = settings_button(track, @"On", @"preference/notifications/true",
                    NSMakeRect(46.56, 3, 37.95, 32), enabled ? colors.accent : colors.secondary,
                    enabled ? colors.card : colors.background);
                [off setAccessibilitySelected:!enabled];
                [on setAccessibilitySelected:enabled];
                [off setAccessibilityRole:NSAccessibilityRadioButtonRole];
                [on setAccessibilityRole:NSAccessibilityRadioButtonRole];
                [off setAccessibilityValue:@(!enabled)];
                [on setAccessibilityValue:@(enabled)];
            } else {
                NSString *field = i == 1 ? @"send_delay" : @"days";
                NSString *key = i == 1 ? @"send_undo_seconds" : @"cache_days";
                NSInteger value = [model[field] integerValue];
                NSString *display = [NSString stringWithFormat:@"%ld %@", value, i == 1 ? @"sec" : @"days"];
                MailSettingsButton *minus = settings_button(track, @"−",
                    settings_preference(key, [@(MAX(i == 1 ? 0 : 1, value - 1)) stringValue]),
                    NSMakeRect(3, 3, 28.75, 32), colors.text, colors.card);
                [minus setAccessibilityLabel:[@"Decrease " stringByAppendingString:labels[i]]];
                MailSettingsButton *number = settings_button(track, display, settings_focus_action(row),
                    NSMakeRect(35.75, 3, 84, 32), highlighted ? colors.accent : colors.text, nil);
                number.font = [NSFont systemFontOfSize:14 weight:NSFontWeightSemibold];
                [number setAccessibilityLabel:[NSString stringWithFormat:@"%@, %@", labels[i], display]];
                MailSettingsButton *plus = settings_button(track, @"+",
                    settings_preference(key, [@(MIN(i == 1 ? 300 : 3650, value + 1)) stringValue]),
                    NSMakeRect(123.75, 3, 28.75, 32), colors.text, colors.card);
                [plus setAccessibilityLabel:[@"Increase " stringByAppendingString:labels[i]]];
            }
        }
        y += rowHeight + 5;
        y += settings_text(view, hints[i], nil, NSMakeRect(20, y, width, 0),
            12, NSFontWeightMedium, colors.secondary, YES);
        if (highlighted) *focused = NSMakeRect(20, top, width, y - top);
        if (i + 1 < labels.count) y += 12;
    }
    return MAX(y, start + 290);
}

static CGFloat settings_signature(NSView *view, CGFloat y, CGFloat width, NSDictionary *model,
    SettingsColors colors, BOOL reset, NSRect *focused) {
    NSString *owner = model[@"owner"] ?: @"";
    if (!owner.length) {
        return y + settings_text(view, @"Select an individual mailbox with a known address to edit its signature.",
            @"signature-unavailable", NSMakeRect(20, y, width, 0), 13, NSFontWeightRegular, colors.text, YES);
    }
    y += settings_text(view, owner, @"signature-owner", NSMakeRect(20, y, width, 0),
        13, NSFontWeightRegular, colors.text, NO) + 12;
    y += settings_text(view, @"Added to new mail, replies and forwards. Leave blank for no signature.",
        nil, NSMakeRect(20, y, width, 0), 12, NSFontWeightMedium, colors.secondary, YES) + 12;
    NSRect rect = NSMakeRect(20, y, width, 146);
    MailSettingsSurface *well = settings_surface(view, rect, 8, colors.background);
    well.identifier = @"signature-scroll";
    NSScrollView *scroll = active.settingsSignatureScroll;
    BOOL reuse = [active.settingsSignatureOwner isEqualToString:owner] && scroll && !reset;
    if (!reuse) {
        scroll = [NSTextView scrollableTextView];
        scroll.drawsBackground = NO;
        scroll.borderType = NSNoBorder;
        scroll.scrollerStyle = NSScrollerStyleOverlay;
        scroll.autohidesScrollers = YES;
    }
    scroll.frame = NSInsetRect(well.bounds, 8, 8);
    NSTextView *editor = (NSTextView *)scroll.documentView;
    if (!reuse) {
        editor.identifier = @"signature-input";
        [editor setAccessibilityLabel:@"Signature"];
        editor.drawsBackground = NO;
        editor.richText = NO;
        editor.importsGraphics = NO;
        editor.allowsUndo = YES;
        editor.automaticQuoteSubstitutionEnabled = NO;
        editor.automaticDashSubstitutionEnabled = NO;
        editor.automaticTextReplacementEnabled = NO;
        editor.textContainerInset = NSZeroSize;
        editor.textContainer.lineFragmentPadding = 0;
        editor.string = model[@"signature"] ?: @"";
    }
    editor.font = [NSFont systemFontOfSize:13];
    editor.textColor = colors.text;
    editor.insertionPointColor = colors.text;
    [well addSubview:scroll];
    active.signatureEditor = editor;
    active.settingsSignatureScroll = scroll;
    active.settingsSignatureOwner = owner;
    *focused = rect;
    return y + 146;
}

static void render_settings(NSDictionary *model, BOOL dark, SettingsColors colors, NSPoint offset,
    BOOL newFocus, BOOL reset) {
    NSInteger focus = [model[@"focus"] integerValue];
    BOOL signature = focus == 8;
    BOOL editing = signature && [model[@"owner"] length];
    BOOL mail = focus >= 4 && !signature;
    BOOL error = [model[@"error"] boolValue];
    CGFloat windowWidth = NSWidth(active.canvas.bounds), windowHeight = NSHeight(active.canvas.bounds);
    CGFloat top = active.window.styleMask & NSWindowStyleMaskFullScreen ? 0 : 56;
    CGFloat panelWidth = MIN(484, windowWidth);
    CGFloat width = panelWidth - 40;
    if (width <= 0 || windowHeight <= top) return;
    MailSettingsScrim *scrim = [[MailSettingsScrim alloc] initWithFrame:active.canvas.bounds];
    scrim.fillColor = [rgb(0x000000) colorWithAlphaComponent:.28];
    scrim.identifier = @"settings-scrim";
    [active.canvas addSubview:scrim];

    MailCanvas *contents = [[MailCanvas alloc] initWithFrame:NSZeroRect];
    CGFloat y = 20;
    y += settings_text(contents, @"Settings", @"settings-title", NSMakeRect(20, y, width, 0),
        21, NSFontWeightBold, colors.text, NO) + 12;
    y = settings_segments(contents, y, width, @[@"Appearance", @"Mail", @"Signature"],
        @[settings_focus_action(0), settings_focus_action(4), settings_focus_action(8)],
        @"Settings sections", signature ? 2 : mail ? 1 : 0, YES, NO, NO, dark, colors) + 12;
    NSRect focused = NSZeroRect;
    if (!editing) {
        active.settingsSignatureScroll = nil;
        active.settingsSignatureOwner = nil;
    }
    if (signature) y = settings_signature(contents, y, width, model, colors, reset, &focused);
    else if (mail) y = settings_mail(contents, y, width, model, focus, colors, &focused);
    else y = settings_appearance(contents, y, width, model, focus, dark, colors, &focused);

    y += 12;
    NSString *hint = error ? @"Couldn’t save. Check settings.toml and folder permissions." :
        editing ? @"↵  New line     Tab  Next tab     Esc  Cancel     ⌘↵  Apply" :
        @"[ ]  Tabs     s  Signature     ↑ ↓  Move     ← →  Change     Esc  Cancel     ↵  Apply";
    y += settings_text(contents, hint, @"appearance-hint", NSMakeRect(20, y, width, 0),
        12, NSFontWeightMedium, error ? colors.accent : colors.secondary, YES) + 12;
    if (!signature) settings_button(contents, @"Reset tab", @"settings/reset", NSMakeRect(20, y, 78.94, 32),
        colors.secondary, colors.card);
    if (editing) settings_button(contents, @"Clear", @"settings/clear", NSMakeRect(20, y, 53.42, 32),
        colors.secondary, colors.card);
    BOOL persistent = [model[@"can_save"] boolValue];
    NSString *saveTitle = persistent ? @"Save" : @"Apply for session";
    CGFloat saveWidth = persistent ? 50.78 : 126.5;
    settings_button(contents, @"Cancel", @"cancel", NSMakeRect(20 + width - saveWidth - 8 - 63.67, y, 63.67, 32),
        colors.text, colors.off);
    settings_button(contents, saveTitle, @"settings/save", NSMakeRect(20 + width - saveWidth, y, saveWidth, 32),
        colors.background, colors.accent);
    y += 52;

    CGFloat height = MIN(y, windowHeight - top);
    MailSettingsSurface *panel = settings_surface(scrim,
        NSMakeRect((windowWidth - panelWidth) / 2, top + (windowHeight - top - height) / 2, panelWidth, height),
        18, colors.card);
    panel.identifier = @"appearance";
    panel.borderColor = colors.border;
    panel.borderWidth = 1;
    panel.wantsLayer = YES;
    panel.layer.cornerRadius = 18;
    panel.layer.masksToBounds = YES;
    [panel setAccessibilityElement:YES];
    [panel setAccessibilityRole:NSAccessibilityGroupRole];
    [panel setAccessibilitySubrole:NSAccessibilityDialogSubrole];
    [panel setAccessibilityLabel:@"Settings"];
    [panel setAccessibilityModal:YES];
    NSScrollView *scroll = [[NSScrollView alloc] initWithFrame:panel.bounds];
    scroll.drawsBackground = NO;
    scroll.borderType = NSNoBorder;
    scroll.scrollerStyle = NSScrollerStyleOverlay;
    scroll.hasVerticalScroller = y > height;
    scroll.autohidesScrollers = YES;
    contents.frame = NSMakeRect(0, 0, panelWidth, y);
    scroll.documentView = contents;
    [panel addSubview:scroll];
    [scroll.contentView scrollToPoint:NSMakePoint(0, MIN(offset.y, y - height))];
    if (editing) {
        [active.window makeFirstResponder:active.signatureEditor];
    } else {
        [active.window makeFirstResponder:scrim];
    }
    if (newFocus && !NSIsEmptyRect(focused)) [contents scrollRectToVisible:focused];
    [scroll reflectScrolledClipView:scroll.contentView];
    active.overlayScroll = scroll;
    active.settingsFocus = focus;
}

static void render_settings_launcher(CGFloat width, SettingsColors colors) {
    BOOL wide = width >= 600;
    CGFloat size = wide ? 104 : 36;
    MailSettingsButton *launcher = settings_button(active.canvas, wide ? @"Settings" : @"", @"settings",
        NSMakeRect(width - 13 - size, 14, size, 28), colors.text, colors.background);
    launcher.font = [NSFont systemFontOfSize:12 weight:NSFontWeightMedium];
    launcher.sliderColor = colors.accent;
    launcher.shortcutColor = colors.secondary;
    launcher.toolTip = @"Settings (⌘,)";
    [launcher setAccessibilityLabel:@"Settings"];
}

static NSDictionary *settings_listing(NSDictionary *model) {
    return @{@"title":model[@"title"], @"owner":model[@"owner"], @"total":model[@"total"],
        @"sections":model[@"section_total"], @"selection":model[@"selection"]};
}

static NSTextField *row_label(MailRow *row, NSString *text, NSRect bounds, CGFloat size,
                              NSFontWeight weight, NSColor *color) {
    if (!row.labels) row.labels = [NSMutableArray array];
    NSUInteger index = row.nextLabel++;
    if (index == row.labels.count) [row.labels addObject:label(row, text, bounds, size, weight, color)];
    NSTextField *field = row.labels[index];
    field.hidden = NO;
    field.frame = bounds;
    field.stringValue = text;
    field.font = [NSFont systemFontOfSize:size weight:weight];
    field.textColor = color;
    field.alignment = NSTextAlignmentLeft;
    return field;
}

static CGFloat render_avatar(MailRow *row, NSDictionary *record, BOOL compact) {
    CGFloat side = compact ? 26 : 30;
    NSRect rect = NSMakeRect(8, (NSHeight(row.bounds) - side) / 2, side, side);
    if (!row.badge) {
        row.badge = [[MailCanvas alloc] initWithFrame:rect];
        row.badge.wantsLayer = YES;
        row.gradient = [CAGradientLayer layer];
        row.gradient.frame = row.badge.bounds;
        row.gradient.cornerRadius = side / 2;
        row.gradient.borderColor = [NSColor colorWithWhite:1 alpha:.12].CGColor;
        row.gradient.borderWidth = 1;
        CALayer *glint = [CALayer layer];
        glint.frame = NSMakeRect(side * .54, side * .13, side * .28, side * .28);
        glint.cornerRadius = side * .14;
        glint.backgroundColor = [NSColor colorWithWhite:1 alpha:.11].CGColor;
        [row.gradient addSublayer:glint];
        [row.badge.layer addSublayer:row.gradient];
        row.initials = label(row.badge, @"", NSMakeRect(0, (side - 16) / 2, side, 16),
            compact ? 11 : 12, NSFontWeightBold, NSColor.whiteColor);
        row.initials.alignment = NSTextAlignmentCenter;
        [row addSubview:row.badge];
    }
    row.gradient.colors = @[
        (__bridge id)rgb([record[@"avatar_top"] unsignedIntValue]).CGColor,
        (__bridge id)rgb([record[@"avatar_bottom"] unsignedIntValue]).CGColor
    ];
    row.initials.stringValue = record[@"initials"];
    return 8 + side + 10;
}

static void render_rows(NSDictionary *model, CGFloat width, CGFloat height, NSColor *text, NSColor *dim, NSColor *accent) {
    NSArray *rows = model[@"rows"];
    BOOL compact = [model[@"compact"] boolValue];
    BOOL showInitials = [model[@"initials"] boolValue];
    CGFloat rowHeight = compact ? 50 : 64;
    NSUInteger selection = [model[@"selection"] unsignedIntegerValue];
    NSDictionary *content = @{
        @"rows": rows, @"compact": model[@"compact"], @"initials": model[@"initials"],
        @"total": model[@"total"], @"section_total": model[@"section_total"],
        @"dark": model[@"dark"], @"accent": model[@"accent"],
        @"frame": [NSValue valueWithRect:NSMakeRect(0, 56, width, height - 90)]
    };
    if (active.listScroll && rows.count && [active.listContent isEqualToDictionary:content] &&
        active.previousSelection == selection && ![model[@"reveal_selection"] boolValue]) {
        [active.canvas addSubview:active.listScroll];
        return;
    }
    if (active.listScroll) {
        [NSNotificationCenter.defaultCenter removeObserver:active name:NSViewBoundsDidChangeNotification object:active.listScroll.contentView];
    }
    NSDictionary *oldContent = active.listContent;
    NSDictionary *oldRows = active.mailRows;
    NSMutableDictionary *oldRecords = [NSMutableDictionary dictionary];
    if ([oldContent[@"compact"] isEqual:content[@"compact"]] &&
        [oldContent[@"initials"] isEqual:content[@"initials"]] &&
        [oldContent[@"dark"] isEqual:content[@"dark"]] &&
        [oldContent[@"accent"] isEqual:content[@"accent"]] &&
        [oldContent[@"frame"] isEqual:content[@"frame"]]) {
        for (NSDictionary *record in oldContent[@"rows"]) oldRecords[record[@"index"]] = record;
    }
    NSMutableDictionary *retainedRows = [NSMutableDictionary dictionary];
    NSMutableSet *retainedKeys = [NSMutableSet set];
    for (NSDictionary *record in rows) {
        NSNumber *index = record[@"index"];
        if ([oldRecords[index] isEqualToDictionary:record] && oldRows[index]) {
            retainedRows[index] = oldRows[index];
            [retainedKeys addObject:index];
        }
    }
    NSMutableArray *reusableRows = [NSMutableArray array];
    for (NSNumber *index in oldRecords) {
        if (![retainedKeys containsObject:index] && oldRows[index]) [reusableRows addObject:oldRows[index]];
    }
    active.listContent = content;
    NSRect frame = NSMakeRect(0, 56, width, height - 90);
    NSScrollView *scroll = active.listScroll;
    if (!scroll) {
        scroll = [[NSScrollView alloc] initWithFrame:frame];
        scroll.drawsBackground = NO;
        scroll.hasVerticalScroller = YES;
        scroll.documentView = [[MailCanvas alloc] initWithFrame:NSZeroRect];
    }
    scroll.frame = frame;
    NSView *list = scroll.documentView;
    for (NSView *child in list.subviews.copy) {
        if (![child isKindOfClass:MailRow.class]) [child removeFromSuperviewWithoutNeedingDisplay];
    }
    if (scroll.superview != active.canvas) [active.canvas addSubview:scroll];
    if (!rows.count) {
        NSTextField *message = label(active.canvas, model[@"notice"], NSMakeRect(16, height / 2, width - 32, 24), 13, NSFontWeightRegular, dim);
        message.alignment = NSTextAlignmentCenter;
    }
    NSUInteger total = [model[@"total"] unsignedIntegerValue];
    CGFloat fullHeight = rowHeight * total + 30 * [model[@"section_total"] unsignedIntegerValue];
    CGFloat top = 0;
    active.updatingList = YES;
    active.rowHeight = rowHeight;
    active.totalRows = total;
    active.listScroll = scroll;
    active.mailRows = [NSMutableDictionary dictionary];
    active.markedRows = [NSMutableSet set];
    active.selectionAccent = accent;
    active.firstRow = 0;
    NSRect highlight = NSZeroRect;
    [CATransaction begin];
    [CATransaction setDisableActions:YES];
    for (NSDictionary *record in rows) {
        CGFloat inset = width >= 760 ? 16 : 8;
        NSString *section = record[@"section"];
        NSUInteger index = [record[@"index"] unsignedIntegerValue];
        NSUInteger headings = [record[@"sections"] unsignedIntegerValue];
        top = rowHeight * index + 30 * (headings - (section.length ? 1 : 0));
        if (record == rows.firstObject) {
            active.firstRow = top;
        }
        if (section.length) {
            label(list, section, NSMakeRect(inset + 8, top + 8, width - 2 * inset - 16, 16),
                11, NSFontWeightSemibold, dim);
            top += 30;
        }
        NSRect bounds = NSMakeRect(inset, top + 4, width - 2 * inset, rowHeight - 8);
        MailRow *retained = retainedRows[@(index)];
        MailRow *row = retained;
        if (!row) {
            row = reusableRows.lastObject ?: [[MailRow alloc] initWithFrame:bounds];
            if (reusableRows.count) [reusableRows removeLastObject];
        }
        row.frame = bounds;
        if (row.superview != list) [list addSubview:row];
        BOOL selected = [record[@"index"] unsignedIntegerValue] == selection;
        if (selected) highlight = NSMakeRect(0, top, 1, rowHeight);
        active.mailRows[@(index)] = row;
        BOOL marked = [record[@"in_visual"] boolValue] || [record[@"marked"] boolValue];
        if (marked) [active.markedRows addObject:@(index)];
        if (selected || marked) {
            row.wantsLayer = YES;
            row.layer.cornerRadius = 10;
            row.layer.backgroundColor = [accent colorWithAlphaComponent:selected ? .19 : .10].CGColor;
        } else {
            row.layer.backgroundColor = NULL;
        }
        if (retained) {
            top += rowHeight;
            continue;
        }
        row.nextLabel = 0;
        BOOL unread = [record[@"unread"] boolValue];
        NSFontWeight weight = unread ? NSFontWeightBold : NSFontWeightMedium;
        CGFloat rowWidth = NSWidth(row.bounds);
        CGFloat y = NSHeight(row.bounds) / 2 - 9;
        CGFloat left = showInitials ? render_avatar(row, record, compact) : 8;
        CGFloat marker = width >= 760 ? left + 168 : rowWidth - 122;
        if (width >= 760) {
            CGFloat subjectX = left + 193;
            CGFloat subjectWidth = MIN(round(width * .29), 420);
            row_label(row, record[@"sender"], NSMakeRect(left, y, 162, 18), 13, weight, text);
            row_label(row, record[@"subject"], NSMakeRect(subjectX, y, subjectWidth, 18), 13, weight, text);
            CGFloat snippetX = subjectX + subjectWidth + 10;
            row_label(row, record[@"snippet"], NSMakeRect(snippetX, y, MAX(1, rowWidth - 113 - snippetX), 18),
                13, NSFontWeightRegular, dim);
        } else {
            CGFloat senderY = compact ? y - 9 : y - 17;
            row_label(row, record[@"sender"], NSMakeRect(left, senderY, MAX(1, rowWidth - left - 140), 18), 13, weight, text);
            row_label(row, record[@"subject"], NSMakeRect(left, senderY + 17, MAX(1, rowWidth - left - 8), 18), 13, weight, text);
            if (!compact) row_label(row, record[@"snippet"], NSMakeRect(left, senderY + 33, MAX(1, rowWidth - left - 8), 18),
                13, NSFontWeightRegular, dim);
            y = senderY;
        }
        if (unread || [record[@"marked"] boolValue])
            row_label(row, [record[@"marked"] boolValue] ? @"✓" : @"•", NSMakeRect(marker, y, 18, 18), 13, weight, accent);
        NSTextField *date = row_label(row, record[@"date"], NSMakeRect(rowWidth - 104, y, 96, 18), 11, NSFontWeightRegular, dim);
        date.alignment = NSTextAlignmentRight;
        if ([record[@"owner"] length]) {
            NSTextField *owner = row_label(row, record[@"owner"], NSMakeRect(rowWidth - 123, y + 16, 115, 15), 10, NSFontWeightRegular, dim);
            owner.alignment = NSTextAlignmentRight;
        }
        for (NSUInteger i = row.nextLabel; i < row.labels.count; i++) row.labels[i].hidden = YES;
        if (!row.hit) {
            row.hit = [NSButton buttonWithTitle:@"" target:active action:@selector(selectRow:)];
            row.hit.bordered = NO;
        }
        row.hit.identifier = record[@"id"];
        row.hit.frame = row.bounds;
        [row.hit setAccessibilityLabel:record[@"subject"]];
        [row.hit removeFromSuperviewWithoutNeedingDisplay];
        [row addSubview:row.hit];
        top += rowHeight;
    }
    NSSet *currentRows = [NSSet setWithArray:active.mailRows.allValues];
    for (NSView *row in oldRows.allValues) {
        if (![currentRows containsObject:row]) [row removeFromSuperviewWithoutNeedingDisplay];
    }
    [CATransaction commit];
    active.lastRow = top;
    [list setFrameSize:NSMakeSize(width, fullHeight)];
    if ([active.filter isEqualToString:model[@"title"]]) {
        [scroll.contentView scrollToPoint:active.listOffset];
        [scroll reflectScrolledClipView:scroll.contentView];
    }
    if (!NSIsEmptyRect(highlight) && ([model[@"reveal_selection"] boolValue] ||
        active.previousSelection != selection || ![active.filter isEqualToString:model[@"title"]])) {
        [list scrollRectToVisible:highlight];
    }
    active.previousSelection = selection;
    active.filter = model[@"title"];
    active.updatingList = NO;
    scroll.contentView.postsBoundsChangedNotifications = YES;
    [NSNotificationCenter.defaultCenter addObserver:active selector:@selector(listDidScroll:)
        name:NSViewBoundsDidChangeNotification object:scroll.contentView];
}

static void render_composer(NSDictionary *form, NSRect bounds, NSColor *text, NSColor *dim, BOOL obscured) {
    if (!active.composer) {
        active.composer = [[MailCanvas alloc] initWithFrame:bounds];
        active.composerID = form[@"id"];
        active.fields = [NSMutableDictionary dictionary];
        [active.canvas addSubview:active.composer];
    }
    active.composer.frame = bounds;
    active.composer.hidden = obscured;
    active.updatingForm = YES;
    active.normalBody = [form[@"normal"] boolValue];
    CGFloat width = NSWidth(bounds), height = NSHeight(bounds);
    CGFloat left = 24, labelWidth = 66;
    CGFloat y = 12;
    for (NSString *name in @[@"To", @"Cc", @"Bcc", @"Subject"]) {
        NSTextField *field = active.fields[name];
        if (!field) {
            label(active.composer, name, NSMakeRect(left, y + 4, labelWidth, 20), 13, NSFontWeightMedium, dim);
            field = [[NSTextField alloc] initWithFrame:NSZeroRect];
            field.identifier = name;
            field.delegate = active;
            field.usesSingleLineMode = YES;
            field.font = [NSFont systemFontOfSize:13];
            active.fields[name] = field;
            [active.composer addSubview:field];
        }
        field.frame = NSMakeRect(left + labelWidth, y, width - left * 2 - labelWidth, 25);
        NSString *value = form[name.lowercaseString] ?: @"";
        NSTextView *editor = (NSTextView *)field.currentEditor;
        if (editor) {
            if (![editor.string isEqualToString:value]) editor.string = value;
        } else if (![field.stringValue isEqualToString:value]) {
            field.stringValue = value;
        }
        y += 33;
    }
    if (!active.body) {
        NSScrollView *scroll = [NSTextView scrollableTextView];
        active.body = (NSTextView *)scroll.documentView;
        active.body.delegate = active;
        active.body.richText = NO;
        active.body.font = [NSFont systemFontOfSize:14];
        active.body.textContainerInset = NSMakeSize(7, 6);
        active.body.drawsBackground = NO;
        [active.composer addSubview:scroll];
    }
    CGFloat bodyHeight = MAX(40, height - y - 102);
    active.body.enclosingScrollView.frame = NSMakeRect(left, y, width - 2 * left, bodyHeight);
    active.body.editable = !active.normalBody;
    NSString *body = form[@"body"] ?: @"";
    if (![active.body.string isEqualToString:body]) active.body.string = body;
    NSRange all = NSMakeRange(0, body.length);
    NSTextStorage *store = active.body.textStorage;
    [store beginEditing];
    [store setAttributes:@{NSFontAttributeName: [NSFont systemFontOfSize:14], NSForegroundColorAttributeName:text} range:all];
    NSFontManager *fonts = NSFontManager.sharedFontManager;
    for (NSDictionary *mark in form[@"formatting"]) {
        NSUInteger start = character_offset(body, [mark[@"start"] unsignedIntegerValue]);
        NSUInteger end = character_offset(body, [mark[@"end"] unsignedIntegerValue]);
        if (end <= start) continue;
        NSRange range = NSMakeRange(start, end - start);
        NSString *style = mark[@"style"];
        if ([style isEqualToString:@"underline"]) {
            [store addAttribute:NSUnderlineStyleAttributeName value:@(NSUnderlineStyleSingle) range:range];
        } else {
            NSFontTraitMask trait = [style isEqualToString:@"bold"] ? NSBoldFontMask : NSItalicFontMask;
            NSMutableArray<NSArray *> *updated = [NSMutableArray array];
            [store enumerateAttribute:NSFontAttributeName inRange:range options:0
                usingBlock:^(NSFont *font, NSRange part, BOOL *stop) {
                    [updated addObject:@[[fonts convertFont:font toHaveTrait:trait], [NSValue valueWithRange:part]]];
                }];
            for (NSArray *pair in updated) [store addAttribute:NSFontAttributeName value:pair[0] range:[pair[1] rangeValue]];
        }
    }
    [store endEditing];
    for (NSView *child in active.composer.subviews.copy) {
        if ([child.identifier hasPrefix:@"composer-control/"]) [child removeFromSuperview];
    }
    MailCanvas *bar = [[MailCanvas alloc] initWithFrame:NSMakeRect(left, y + bodyHeight + 4, width - 2 * left, 90)];
    bar.identifier = @"composer-control/actions";
    [active.composer addSubview:bar];
    CGFloat x = 0;
    for (NSArray<NSString *> *pair in @[
        @[@"B", @"format_bold"], @[@"I", @"format_italic"], @[@"U", @"format_underline"], @[@"Clear", @"clear_formatting"],
        @[@"Attach", @"attach_files"], @[@"Discard", @"discard"], @[@"Save Draft", @"save_draft"], @[@"Send", @"send"]
    ]) {
        CGFloat w = MAX(32, pair[0].length * 7 + 15);
        button(bar, pair[0], pair[1], NSMakeRect(x, 0, w, 26));
        x += w + 3;
    }
    NSUInteger index = 0;
    x = 0;
    CGFloat attachmentY = 30;
    for (NSString *file in form[@"attachments"]) {
        CGFloat w = MIN(185, MAX(50, file.length * 7 + 25));
        if (x + w > NSWidth(bar.bounds)) { x = 0; attachmentY += 24; }
        if (attachmentY > 66) break;
        button(bar, [file stringByAppendingString:@"  ×"], [NSString stringWithFormat:@"remove_attachment/%lu", index],
            NSMakeRect(x, attachmentY, w, 24));
        x += w + 3;
        index++;
    }
    if (!obscured) {
        NSString *focus = form[@"focus"];
        NSTextField *field = active.fields[focus];
        BOOL bodyFocus = [focus isEqualToString:@"Body"];
        if (bodyFocus && active.window.firstResponder != active.body) [active.window makeFirstResponder:active.body];
        else if (field && field.currentEditor != active.window.firstResponder) [active.window makeFirstResponder:field];
        NSTextView *editor = bodyFocus ? active.body : (NSTextView *)field.currentEditor;
        if (editor) {
            NSUInteger start = character_offset(editor.string, [form[@"start"] unsignedIntegerValue]);
            NSUInteger end = character_offset(editor.string, [form[@"end"] unsignedIntegerValue]);
            NSRange selection = NSMakeRange(start, MAX(start, end) - start);
            if (!NSEqualRanges(editor.selectedRange, selection)) {
                editor.selectedRange = selection;
                [editor scrollRangeToVisible:selection];
            }
        }
    }
    active.updatingForm = NO;
}

static void render_reader(NSDictionary *model, NSRect bounds) {
    if (!active.reader) {
        WKWebViewConfiguration *config = [WKWebViewConfiguration new];
        config.websiteDataStore = WKWebsiteDataStore.nonPersistentDataStore;
        config.defaultWebpagePreferences.allowsContentJavaScript = NO;
        active.reader = [[WKWebView alloc] initWithFrame:bounds configuration:config];
        active.reader.navigationDelegate = active;
        active.currentMessage = NSNotFound;
    }
    active.reader.frame = bounds;
    [active.canvas addSubview:active.reader];
    NSString *document = model[@"document"];
    if (![active.document isEqualToString:document]) {
        active.document = document;
        active.currentMessage = NSNotFound;
        [active.reader loadHTMLString:document baseURL:nil];
    } else {
        NSUInteger index = [model[@"message_index"] unsignedIntegerValue];
        if (index != active.currentMessage) {
            active.currentMessage = index;
            NSString *script = [NSString stringWithFormat:
                @"document.getElementById('rm-msg-%lu')?.scrollIntoView({block:'nearest'})", index];
            [active.reader evaluateJavaScript:script completionHandler:nil];
        }
    }
}

void rmail_ui_scroll(int32_t pixels) {
    @autoreleasepool {
        NSString *script = [NSString stringWithFormat:@"window.scrollBy(0,%d)", pixels];
        [active.reader evaluateJavaScript:script completionHandler:nil];
    }
}

int32_t rmail_ui_open_benchmark(void) {
    @autoreleasepool {
        if (active) return 1;
        active = [MailWindow new];
        active.events = [NSMutableArray array];
        active.canvas = [[MailCanvas alloc] initWithFrame:NSMakeRect(0, 0, 1180, 720)];
        return 0;
    }
}

uint64_t rmail_ui_viewport_height(void) {
    return (uint64_t)MAX(0, NSHeight(active.canvas.bounds) - 90);
}

bool rmail_ui_select_row(uint64_t index, bool reveal,
    const uint8_t *pending, size_t pending_len, const uint8_t *notice, size_t notice_len) {
    @autoreleasepool {
        if (active.listScroll.superview != active.canvas || active.overlayName.length) return false;
        NSNumber *key = @(index);
        NSView *row = active.mailRows[key];
        if (reveal && !row && active.totalRows) return false;
        if (reveal && row) {
            NSRect frame = row.frame;
            NSRect viewport = active.listScroll.contentView.bounds;
            CGFloat below = NSHeight(viewport);
            CGFloat top = NSMinY(viewport);
            if (NSMinY(frame) < top) top = NSMinY(frame);
            else if (NSMaxY(frame) > NSMaxY(viewport)) top = NSMaxY(frame) - below;
            CGFloat totalHeight = NSHeight(active.listScroll.documentView.bounds);
            if ((active.firstRow > 0 && top < active.firstRow + active.rowHeight * 4) ||
                (active.lastRow < totalHeight && top + below > active.lastRow - active.rowHeight * 4)) return false;
        }
        [CATransaction begin];
        [CATransaction setDisableActions:YES];
        if (row && active.previousSelection != index) {
            NSNumber *oldKey = @(active.previousSelection);
            NSView *old = active.mailRows[oldKey];
            old.layer.backgroundColor = [active.markedRows containsObject:oldKey] ?
                [active.selectionAccent colorWithAlphaComponent:.10].CGColor : NULL;
            row.wantsLayer = YES;
            row.layer.cornerRadius = 10;
            row.layer.backgroundColor = [active.selectionAccent colorWithAlphaComponent:.19].CGColor;
            active.previousSelection = index;
            active.positionLabel.stringValue =
                [NSString stringWithFormat:@"%llu/%lu", index + 1, active.totalRows];
        }
        if (reveal && row) {
            active.updatingList = YES;
            [row scrollRectToVisible:row.bounds];
            active.updatingList = NO;
        }
        NSString *pendingText = pending_len ? utf8(pending, pending_len) : @"";
        if (![active.pendingLabel.stringValue isEqualToString:pendingText]) active.pendingLabel.stringValue = pendingText;
        NSString *noticeText = notice_len ? utf8(notice, notice_len) : @"";
        if (![active.noticeLabel.stringValue isEqualToString:noticeText]) active.noticeLabel.stringValue = noticeText;
        [CATransaction commit];
        [active.window displayIfNeeded];
        return true;
    }
}

int32_t rmail_ui_present(const uint8_t *bytes, size_t count) {
    @autoreleasepool {
        NSData *data = [NSData dataWithBytes:bytes length:count];
        NSDictionary *model = [NSJSONSerialization JSONObjectWithData:data options:0 error:nil];
        if (![model isKindOfClass:NSDictionary.class] || !active) return 1;
        NSString *overlay = model[@"overlay"];
        BOOL sameOverlay = [active.overlayName isEqualToString:overlay];
        BOOL wasSettings = [active.overlayName isEqualToString:@"Settings"];
        NSDictionary *settings = [model[@"settings"] isKindOfClass:NSDictionary.class] ? model[@"settings"] : nil;
        BOOL mailbox = [model[@"pane"] isEqualToString:@"mailbox"];
        BOOL reader = [model[@"pane"] isEqualToString:@"reader"];
        CGFloat width = NSWidth(active.canvas.bounds), height = NSHeight(active.canvas.bounds);
        BOOL reset = active.resetOverlayInput;
        if (settings && !wasSettings) {
            active.settingsPreviousResponder = active.window.firstResponder;
            if (mailbox && active.listScroll.superview == active.canvas) {
                active.settingsListFrame = [NSValue valueWithRect:active.listScroll.frame];
                active.settingsListOffset = active.listScroll.contentView.bounds.origin;
                active.settingsListing = settings_listing(model);
            }
        }
        BOOL restoreList = wasSettings && !settings && mailbox && [model[@"restore_list_offset"] boolValue] &&
            NSHeight(active.settingsListFrame.rectValue) == height - 90 &&
            [active.settingsListing isEqualToDictionary:settings_listing(model)];
        NSTextView *fieldEditor = (NSTextView *)active.overlayInput.currentEditor;
        NSString *inputText = sameOverlay && !reset ? (fieldEditor.string ?: active.overlayInput.stringValue) : nil;
        NSRange inputSelection = fieldEditor.selectedRange;
        NSPoint overlayOffset = sameOverlay ? active.overlayScroll.contentView.bounds.origin : NSZeroPoint;
        if (settings && active.settingsFocus / 4 != [settings[@"focus"] integerValue] / 4) overlayOffset = NSZeroPoint;
        active.overlayName = overlay;
        active.overlayInput = nil;
        active.overlayScroll = nil;
        active.resetOverlayInput = NO;
        NSDictionary *form = [model[@"form"] isKindOfClass:NSDictionary.class] ? model[@"form"] : nil;
        if (active.listScroll) {
            active.listOffset = active.listScroll.contentView.bounds.origin;
        }
        if (restoreList) active.listOffset = active.settingsListOffset;
        if (!form || ![active.composerID isEqualToString:form[@"id"]]) {
            [active.composer removeFromSuperview];
            active.composer = nil;
            active.body = nil;
            active.normalBody = NO;
        }
        for (NSView *child in active.canvas.subviews.copy) {
            BOOL mountedReader = reader && child == active.reader && (!overlay.length || settings);
            if (child != active.composer && !(mailbox && child == active.listScroll) && !mountedReader)
                [child removeFromSuperview];
        }
        BOOL dark = [model[@"dark"] boolValue];
        active.window.appearance = [NSAppearance appearanceNamed:dark ? NSAppearanceNameDarkAqua : NSAppearanceNameAqua];
        NSColor *text = dark ? NSColor.whiteColor : [NSColor colorWithWhite:.075 alpha:1];
        NSColor *dim = dark ? [NSColor colorWithWhite:.70 alpha:1] : [NSColor colorWithWhite:.38 alpha:1];
        active.canvas.layer.backgroundColor = [NSColor colorWithWhite:dark ? .10 : 1 alpha:1].CGColor;
        active.signatureEditor = nil;
        NSColor *accent = accent_color(model[@"accent"], dark);
        SettingsColors settingsColors = settings_colors(dark, accent);
        label(active.canvas, model[@"title"], NSMakeRect(reader ? 158 : 86, 15, width - 270, 30), 21, NSFontWeightBold, text);
        if (reader) {
            button(active.canvas, @"‹  Back", @"back_to_list", NSMakeRect(86, 15, 70, 27));
            button(active.canvas, @"Files", @"attachments", NSMakeRect(width - 254, 15, 60, 27));
            button(active.canvas, @"Reply", @"reply", NSMakeRect(width - 187, 15, 60, 27));
            if ([model[@"live"] boolValue] && ![model[@"remote_images"] boolValue] && width > 680)
                button(active.canvas, @"Load Images", @"load_images", NSMakeRect(width - 354, 15, 94, 27));
        } else if (!form) {
            button(active.canvas, @"Compose", @"compose", NSMakeRect(width - 210, 15, 84, 27));
            if (width > 650) button(active.canvas, @"Search", @"search", NSMakeRect(width - 287, 15, 68, 27));
        }
        if (!form && !settings) render_settings_launcher(width, settingsColors);
        if (reader) {
            if (active.window && (!overlay.length || settings)) render_reader(model, NSMakeRect(0, 56, width, height - 90));
        } else if (form) {
            render_composer(form, NSMakeRect(0, 52, width, height - 79), text, dim, overlay.length > 0);
        } else {
            NSDictionary *rowModel = model;
            if (restoreList) {
                NSMutableDictionary *restored = model.mutableCopy;
                restored[@"reveal_selection"] = @NO;
                rowModel = restored;
            }
            render_rows(rowModel, width, height, text, dim, accent);
            if (restoreList) {
                NSClipView *clip = active.listScroll.contentView;
                active.updatingList = YES;
                [clip scrollToPoint:active.settingsListOffset];
                [active.listScroll reflectScrolledClipView:clip];
                active.updatingList = NO;
            }
        }
        label(active.canvas, model[@"mode"], NSMakeRect(12, height - 25, 82, 16), 11, NSFontWeightSemibold, accent);
        active.pendingLabel = label(active.canvas, model[@"pending"], NSMakeRect(94, height - 25, 100, 16), 11, NSFontWeightRegular, dim);
        if ([model[@"live"] boolValue] && width > 650) {
            button(active.canvas, [model[@"owner"] length] ? model[@"owner"] : @"Accounts", @"accounts", NSMakeRect(width - 400, height - 30, 200, 25));
        }
        active.noticeLabel = label(active.canvas, model[@"notice"], NSMakeRect(195, height - 25, MAX(1, width - ([model[@"live"] boolValue] && width > 650 ? 600 : 395)), 16), 11, NSFontWeightRegular, dim);
        active.positionLabel = label(active.canvas, model[@"position"], NSMakeRect(width - 190, height - 25, 72, 16), 11, NSFontWeightRegular, dim);
        label(active.canvas, model[@"status"], NSMakeRect(width - 110, height - 25, 105, 16), 11, NSFontWeightRegular, dim);

        if (settings) {
            render_settings(settings, dark, settingsColors, overlayOffset,
                !sameOverlay || active.settingsFocus != [settings[@"focus"] integerValue], reset);
        } else if ([overlay isEqualToString:@"Search"] || [overlay isEqualToString:@"Command Palette"] ||
            [overlay isEqualToString:@"Save Search"]) {
            NSTextField *input = [[NSTextField alloc] initWithFrame:NSMakeRect(width * .18, 69, width * .64, 30)];
            if ([overlay isEqualToString:@"Save Search"]) input.placeholderString = @"Name this search";
            else input.placeholderString = [overlay isEqualToString:@"Search"] ? @"Search cached mail" : @"Command or mailbox";
            input.target = active;
            input.action = @selector(submit:);
            if (inputText) input.stringValue = inputText;
            active.overlayInput = input;
            [active.canvas addSubview:input];
            [active.window makeFirstResponder:input];
            if (inputText && NSMaxRange(inputSelection) <= inputText.length) {
                ((NSTextView *)input.currentEditor).selectedRange = inputSelection;
            }
        } else if (overlay.length) {
            CGFloat x = width * .2, w = width * .6;
            CGFloat panelHeight = MIN(360, height - 100);
            MailCanvas *panel = [[MailCanvas alloc] initWithFrame:NSMakeRect(x, 70, w, panelHeight)];
            panel.wantsLayer = YES;
            panel.layer.cornerRadius = 12;
            panel.layer.backgroundColor = NSColor.windowBackgroundColor.CGColor;
            [active.canvas addSubview:panel];
            label(panel, overlay, NSMakeRect(18, 16, w - 80, 24), 19, NSFontWeightSemibold, text);
            button(panel, @"Done", @"cancel", NSMakeRect(w - 76, 15, 60, 26));
            NSScrollView *scroll = [[NSScrollView alloc] initWithFrame:NSMakeRect(12, 49, w - 24, panelHeight - 60)];
            scroll.hasVerticalScroller = YES;
            scroll.drawsBackground = NO;
            MailCanvas *contents = [[MailCanvas alloc] initWithFrame:scroll.bounds];
            scroll.documentView = contents;
            [panel addSubview:scroll];
            active.overlayScroll = scroll;
            id selection = model[@"overlay_selection"];
            NSUInteger selected = [selection isKindOfClass:NSNumber.class] ? [selection unsignedIntegerValue] : NSNotFound;
            NSUInteger index = 0;
            NSRect selectedRect = NSZeroRect;
            CGFloat y = 0;
            for (NSDictionary *element in model[@"elements"]) {
                if (![element[@"key"] hasPrefix:@"overlay-"]) continue;
                label(contents, element[@"text"], NSMakeRect(6, y, w - 36, 20), 13, NSFontWeightRegular, text);
                y += 22;
            }
            for (NSDictionary *control in model[@"controls"]) {
                NSString *secondary = control[@"secondary"];
                NSRect bounds = NSMakeRect(4, y, w - (secondary.length ? 114 : 34), 25);
                if (index++ == selected) {
                    selectedRect = bounds;
                    MailCanvas *highlight = [[MailCanvas alloc] initWithFrame:bounds];
                    highlight.wantsLayer = YES;
                    highlight.layer.cornerRadius = 5;
                    highlight.layer.backgroundColor = [accent colorWithAlphaComponent:.3].CGColor;
                    [contents addSubview:highlight];
                    bounds = NSInsetRect(bounds, 3, 3);
                }
                button(contents, control[@"title"], control[@"action"], bounds);
                if (secondary.length) button(contents, [secondary hasPrefix:@"attachment/"] ? @"Save" : @"Remove", secondary, NSMakeRect(w - 103, y, 72, 25));
                y += 29;
            }
            [contents setFrameSize:NSMakeSize(w - 24, y)];
            [scroll.contentView scrollToPoint:overlayOffset];
            if (!NSIsEmptyRect(selectedRect)) [contents scrollRectToVisible:selectedRect];
            [scroll reflectScrolledClipView:scroll.contentView];
            [active.window makeFirstResponder:active.canvas];
        }
        if (wasSettings && !settings) {
            active.settingsSignatureScroll = nil;
            active.settingsSignatureOwner = nil;
            active.settingsListFrame = nil;
            active.settingsListing = nil;
            NSResponder *previous = active.settingsPreviousResponder;
            if ([previous isKindOfClass:NSView.class] && ((NSView *)previous).window != active.window) previous = nil;
            if (!overlay.length) [active.window makeFirstResponder:previous];
            active.settingsPreviousResponder = nil;
        }
        [active.window displayIfNeeded];
        return 0;
    }
}

#import <CommonCrypto/CommonDigest.h>

bool rmail_system_dark(void) {
    @autoreleasepool {
        NSString *style = [NSUserDefaults.standardUserDefaults stringForKey:@"AppleInterfaceStyle"];
        return [style isEqualToString:@"Dark"];
    }
}

int64_t rmail_read_private(const uint8_t *path_bytes, size_t path_len, uint8_t *buf, size_t capacity) {
    @autoreleasepool {
        if (!path_len || memchr(path_bytes, 0, path_len)) return -1;
        NSString *path = utf8(path_bytes, path_len);
        if (!path.isAbsolutePath) return -1;
        int fd = open(path.fileSystemRepresentation, O_RDONLY | O_NONBLOCK | O_CLOEXEC | O_NOFOLLOW);
        if (fd < 0) return errno == ENOENT ? 0 : -1;
        struct stat info;
        if (fstat(fd, &info) != 0 || !S_ISREG(info.st_mode) || info.st_size < 0 ||
            (uint64_t)info.st_size >= capacity) {
            close(fd);
            return -1;
        }
        size_t used = 0;
        while (used < capacity) {
            ssize_t n = read(fd, buf + used, capacity - used);
            if (n < 0 && errno == EINTR) continue;
            if (n < 0) { close(fd); return -1; }
            if (n == 0) break;
            used += (size_t)n;
        }
        close(fd);
        return used < capacity ? (int64_t)used : -1;
    }
}

int32_t rmail_write_private(const uint8_t *path_bytes, size_t path_len, const uint8_t *data, size_t length) {
    @autoreleasepool {
        if (!path_len || memchr(path_bytes, 0, path_len)) return 1;
        NSString *path = utf8(path_bytes, path_len);
        if (!path.isAbsolutePath) return 1;
        const char *target = path.fileSystemRepresentation;
        struct stat info;
        if (lstat(target, &info) == 0 && !S_ISREG(info.st_mode)) return 1;
        const char *pattern = [path.stringByDeletingLastPathComponent
            stringByAppendingPathComponent:@".rune-mail.XXXXXX"].fileSystemRepresentation;
        char tmp[PATH_MAX];
        if (strlcpy(tmp, pattern, sizeof(tmp)) >= sizeof(tmp)) return 1;
        int fd = mkstemp(tmp);
        if (fd < 0) return 1;
        size_t used = 0;
        while (used < length) {
            ssize_t n = write(fd, data + used, length - used);
            if (n < 0 && errno == EINTR) continue;
            if (n <= 0) break;
            used += (size_t)n;
        }
        BOOL synced = used == length && fsync(fd) == 0;
        int closeResult = close(fd);
        BOOL saved = synced && closeResult == 0 && rename(tmp, target) == 0;
        if (!saved) unlink(tmp);
        return !saved;
    }
}

void rmail_sha256(const uint8_t *bytes, size_t count, uint8_t *digest, size_t capacity) {
    if (capacity >= CC_SHA256_DIGEST_LENGTH && count <= UINT32_MAX) {
        CC_SHA256(bytes, (CC_LONG)count, digest);
    }
}

int64_t rmail_tomorrow_morning(void) {
    @autoreleasepool {
        NSCalendar *calendar = NSCalendar.currentCalendar;
        NSDate *tomorrow = [calendar dateByAddingUnit:NSCalendarUnitDay value:1 toDate:NSDate.date options:0];
        NSDate *morning = [calendar dateBySettingHour:9 minute:0 second:0 ofDate:tomorrow options:0];
        return (int64_t)(morning.timeIntervalSince1970 * 1000);
    }
}

bool rmail_temp_directory(const uint8_t *bytes, size_t count) {
    @autoreleasepool {
        if (!count || memchr(bytes, 0, count)) return false;
        NSString *path = utf8(bytes, count);
        if (!path.isAbsolutePath) return false;
        char canonical[PATH_MAX];
        struct stat info;
        return realpath(path.fileSystemRepresentation, canonical) && is_temp_path(canonical) &&
            stat(canonical, &info) == 0 && S_ISDIR(info.st_mode);
    }
}

void rmail_uuid(uint8_t *bytes, size_t count) {
    @autoreleasepool {
        if (count < 36) return;
        NSString *uuid = NSUUID.UUID.UUIDString.lowercaseString;
        memcpy(bytes, uuid.UTF8String, 36);
    }
}

void rmail_pick_attachments(void) {
    @autoreleasepool {
        if (!active.window) return;
        NSOpenPanel *panel = NSOpenPanel.openPanel;
        panel.canChooseDirectories = NO;
        panel.allowsMultipleSelection = YES;
        [panel beginSheetModalForWindow:active.window completionHandler:^(NSModalResponse result) {
            if (result != NSModalResponseOK) return;
            NSArray *paths = [panel.URLs valueForKey:@"path"];
            NSData *data = [NSJSONSerialization dataWithJSONObject:paths options:0 error:nil];
            NSString *json = [[NSString alloc] initWithData:data encoding:NSUTF8StringEncoding];
            if (json.length) [active.events addObject:@[@(MailAttachments), json]];
        }];
    }
}

void rmail_open_user_link(const uint8_t *url_bytes, size_t url_len, const uint8_t *warning_bytes, size_t warning_len) {
    @autoreleasepool {
        if (!active.window) return;
        NSString *value = utf8(url_bytes, url_len);
        NSURL *url = [NSURL URLWithString:value];
        NSString *scheme = url.scheme.lowercaseString;
        if (![@[@"http", @"https", @"mailto"] containsObject:scheme ?: @""]) return;
        if (warning_len) {
            NSAlert *alert = [NSAlert new];
            alert.messageText = @"Open this link?";
            alert.informativeText = [NSString stringWithFormat:@"%@\n\n%@", utf8(warning_bytes, warning_len), value];
            [alert addButtonWithTitle:@"Cancel"];
            [alert addButtonWithTitle:@"Open Link"];
            [alert beginSheetModalForWindow:active.window completionHandler:^(NSModalResponse result) {
                if (result == NSAlertSecondButtonReturn) [NSWorkspace.sharedWorkspace openURL:url];
            }];
        } else {
            [NSWorkspace.sharedWorkspace openURL:url];
        }
    }
}

int32_t rmail_run_worker(const uint8_t *mode_bytes, size_t mode_len, const uint8_t *db_bytes, size_t db_len, uint32_t days) {
    @autoreleasepool {
        if (!active.window) return 1;
        NSString *mode = utf8(mode_bytes, mode_len);
        if (![@[@"login", @"sync", @"logout", @"add"] containsObject:mode ?: @""]) return 1;
        NSString *db = utf8(db_bytes, db_len);
        if (!db.isAbsolutePath || active.workers[db].running) return 1;
        NSString *selfPath = NSProcessInfo.processInfo.arguments.firstObject;
        NSURL *bin = [NSURL fileURLWithPath:selfPath.stringByResolvingSymlinksInPath];
        NSURL *workerURL = [bin.URLByDeletingLastPathComponent URLByAppendingPathComponent:@"bloodmail-cli"];
        NSTask *task = [NSTask new];
        task.executableURL = workerURL;
        task.arguments = [mode isEqualToString:@"sync"] ? @[mode, @"--watch", @"--days", [@(days) stringValue]] : @[mode];
        if ([mode isEqualToString:@"add"]) task.arguments = @[@"login", @"--additional"];
        NSMutableDictionary *environment = NSProcessInfo.processInfo.environment.mutableCopy;
        environment[@"RUNE_MAIL_DB"] = db;
        task.environment = environment;
        task.standardInput = NSFileHandle.fileHandleWithNullDevice;
        NSPipe *output = [mode isEqualToString:@"add"] ? NSPipe.pipe : nil;
        task.standardOutput = output ?: NSFileHandle.fileHandleWithNullDevice;
        task.standardError = NSFileHandle.fileHandleWithNullDevice;
        task.terminationHandler = ^(NSTask *finished) {
            dispatch_async(dispatch_get_main_queue(), ^{
                if (active.workers[db] != finished) return;
                [active.workers removeObjectForKey:db];
                NSString *result = [NSString stringWithFormat:@"worker/%@/%d", mode, finished.terminationStatus];
                if (output && finished.terminationStatus == 0) {
                    NSData *bytes = [output.fileHandleForReading readDataToEndOfFile];
                    NSString *path = [[NSString alloc] initWithData:bytes encoding:NSUTF8StringEncoding];
                    result = [@"worker/add/0/" stringByAppendingString:[path stringByTrimmingCharactersInSet:NSCharacterSet.newlineCharacterSet] ?: @""];
                }
                [active.events addObject:@[@(MailAction), result]];
            });
        };
        NSError *error = nil;
        if (![task launchAndReturnError:&error]) return 1;
        active.workers[db] = task;
        return 0;
    }
}

static NSMutableArray<NSString *> *previewFolders;

void rmail_stop_worker(void) {
    @autoreleasepool {
        for (NSString *folder in previewFolders) [NSFileManager.defaultManager removeItemAtPath:folder error:nil];
        previewFolders = nil;
        NSArray *tasks = [active.workers.allValues arrayByAddingObjectsFromArray:active.searches.allValues];
        [active.workers removeAllObjects];
        [active.searches removeAllObjects];
        [active.stamps removeAllObjects];
        for (NSTask *task in tasks) if (task.running) [task terminate];
        for (NSTask *task in tasks) [task waitUntilExit];
    }
}

int32_t rmail_received_file(const uint8_t *name_bytes, size_t name_len, const uint8_t *bytes, size_t length, bool preview) {
    @autoreleasepool {
        if (!active.window || memchr(name_bytes, 0, name_len)) return 1;
        NSString *name = utf8(name_bytes, name_len);
        if (!name.length || ![name.lastPathComponent isEqualToString:name] ||
            [name isEqualToString:@"."] || [name isEqualToString:@".."]) return 1;
        NSData *data = [NSData dataWithBytes:bytes length:length];
        if (!preview) {
            NSSavePanel *panel = NSSavePanel.savePanel;
            panel.nameFieldStringValue = name;
            [panel beginSheetModalForWindow:active.window completionHandler:^(NSModalResponse result) {
                if (result == NSModalResponseOK && ![data writeToURL:panel.URL options:NSDataWritingAtomic error:nil]) {
                    [active.events addObject:@[@(MailAction), @"attachment_failed"]];
                }
            }];
            return 0;
        }
        char pattern[] = "/tmp/rune-mail-preview.XXXXXX";
        if (!mkdtemp(pattern)) return 1;
        NSString *folder = [NSFileManager.defaultManager stringWithFileSystemRepresentation:pattern length:strlen(pattern)];
        NSString *path = [folder stringByAppendingPathComponent:name];
        if (![data writeToFile:path options:NSDataWritingWithoutOverwriting error:nil]) {
            [NSFileManager.defaultManager removeItemAtPath:folder error:nil];
            return 1;
        }
        if (!previewFolders) previewFolders = [NSMutableArray array];
        [previewFolders addObject:folder];
        active.preview = [NSURL fileURLWithPath:path];
        QLPreviewPanel *panel = QLPreviewPanel.sharedPreviewPanel;
        [panel makeKeyAndOrderFront:nil];
        [panel reloadData];
        return 0;
    }
}

static NSString *demoDirectory;

int64_t rmail_demo_path(uint8_t *bytes, size_t count) {
    @autoreleasepool {
        NSBundle *bundle = NSBundle.mainBundle;
        if (![bundle.bundleIdentifier isEqualToString:@"dev.runemail.blood"]) return -1;
        NSURL *source = [bundle URLForResource:@"fixture" withExtension:@"db"];
        if (!source) return -1;
        char directory[] = "/tmp/rune-mail-blood-bundle.XXXXXX";
        if (!mkdtemp(directory)) return -1;
        demoDirectory = [NSFileManager.defaultManager stringWithFileSystemRepresentation:directory length:strlen(directory)];
        NSString *db = [demoDirectory stringByAppendingPathComponent:@"mail.db"];
        NSData *data = [db dataUsingEncoding:NSUTF8StringEncoding];
        if (data.length >= count ||
            ![NSFileManager.defaultManager copyItemAtURL:source toURL:[NSURL fileURLWithPath:db] error:nil] ||
            chmod(db.fileSystemRepresentation, 0600) != 0) {
            [NSFileManager.defaultManager removeItemAtPath:demoDirectory error:nil];
            demoDirectory = nil;
            return -1;
        }
        memcpy(bytes, data.bytes, data.length);
        return (int64_t)data.length;
    }
}

void rmail_demo_cleanup(void) {
    @autoreleasepool {
        if (demoDirectory) [NSFileManager.defaultManager removeItemAtPath:demoDirectory error:nil];
        demoDirectory = nil;
    }
}

bool rmail_changed(const uint8_t *path_bytes, size_t count) {
    @autoreleasepool {
        NSString *path = utf8(path_bytes, count);
        if (!path.length || !active) return false;
        NSMutableString *stamp = [NSMutableString string];
        for (NSString *file in @[path, [path stringByAppendingString:@"-wal"]]) {
            struct stat info;
            if (stat(file.fileSystemRepresentation, &info) == 0) {
                [stamp appendFormat:@"%lld/%ld/%ld;", info.st_size, info.st_mtimespec.tv_sec, info.st_mtimespec.tv_nsec];
            }
        }
        BOOL changed = ![active.stamps[path] isEqualToString:stamp];
        active.stamps[path] = stamp;
        return changed;
    }
}

void rmail_notification_settings(bool enabled, bool explicit) {
    @autoreleasepool {
        if (!enabled || !active.window || !NSBundle.mainBundle.bundleIdentifier.length) return;
        UNUserNotificationCenter *center = UNUserNotificationCenter.currentNotificationCenter;
        [center getNotificationSettingsWithCompletionHandler:^(UNNotificationSettings *settings) {
            if (settings.authorizationStatus == UNAuthorizationStatusNotDetermined) {
                [center requestAuthorizationWithOptions:UNAuthorizationOptionAlert completionHandler:^(BOOL granted, NSError *error) {}];
            } else if (explicit && settings.authorizationStatus == UNAuthorizationStatusDenied) {
                dispatch_async(dispatch_get_main_queue(), ^{
                    [NSWorkspace.sharedWorkspace openURL:[NSURL URLWithString:@"x-apple.systempreferences:com.apple.Notifications-Settings.extension"]];
                });
            }
        }];
    }
}

void rmail_notify(uint64_t count) {
    @autoreleasepool {
        if (!count || !active.window || NSApp.active || !NSBundle.mainBundle.bundleIdentifier.length) return;
        UNMutableNotificationContent *content = [UNMutableNotificationContent new];
        content.title = @"Bloodmail";
        content.body = [NSString stringWithFormat:@"%llu new unread Inbox message%@", count, count == 1 ? @"" : @"s"];
        UNNotificationRequest *request = [UNNotificationRequest requestWithIdentifier:NSUUID.UUID.UUIDString content:content trigger:nil];
        [UNUserNotificationCenter.currentNotificationCenter addNotificationRequest:request withCompletionHandler:nil];
    }
}

int32_t rmail_search(const uint8_t *db_bytes, size_t db_len, const uint8_t *query_bytes, size_t query_len) {
    @autoreleasepool {
        NSString *path = utf8(db_bytes, db_len);
        NSString *query = utf8(query_bytes, query_len);
        if (!active.window || !path.isAbsolutePath || !query.length || query_len > 4096) return 1;
        NSTask *previous = active.searches[path];
        [active.searches removeObjectForKey:path];
        if (previous.running) [previous terminate];
        NSTask *task = [NSTask new];
        NSString *selfPath = NSProcessInfo.processInfo.arguments.firstObject;
        NSURL *bin = [NSURL fileURLWithPath:selfPath.stringByResolvingSymlinksInPath];
        task.executableURL = [bin.URLByDeletingLastPathComponent URLByAppendingPathComponent:@"bloodmail-cli"];
        task.arguments = @[@"search", @"--online", query];
        NSMutableDictionary *environment = NSProcessInfo.processInfo.environment.mutableCopy;
        environment[@"RUNE_MAIL_DB"] = path;
        task.environment = environment;
        task.standardInput = NSFileHandle.fileHandleWithNullDevice;
        task.standardError = NSFileHandle.fileHandleWithNullDevice;
        NSPipe *pipe = NSPipe.pipe;
        task.standardOutput = pipe;
        task.terminationHandler = ^(NSTask *finished) {
            NSData *data = [pipe.fileHandleForReading readDataToEndOfFile];
            id ids = data.length ? [NSJSONSerialization JSONObjectWithData:data options:0 error:nil] : nil;
            BOOL success = finished.terminationStatus == 0 && [ids isKindOfClass:NSArray.class];
            NSDictionary *output = @{@"path": path, @"query": query, @"success": @(success), @"ids": success ? ids : @[]};
            NSData *json = [NSJSONSerialization dataWithJSONObject:output options:0 error:nil];
            NSString *text = [[NSString alloc] initWithData:json encoding:NSUTF8StringEncoding];
            dispatch_async(dispatch_get_main_queue(), ^{
                if (active.searches[path] != finished) return;
                [active.searches removeObjectForKey:path];
                if (text) [active.events addObject:@[@(MailSearch), text]];
            });
        };
        if (![task launchAndReturnError:nil]) return 1;
        active.searches[path] = task;
        return 0;
    }
}
