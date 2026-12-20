// Event-driven macOS shortcut monitor backed by a listen-only CGEventTap.
// Discards ordinary typing immediately inside the tap callback and never
// retains text outside active shortcut combinations.
#import <Carbon/Carbon.h>
#import <CoreGraphics/CoreGraphics.h>
#import <Foundation/Foundation.h>

static const NSUInteger kBlueSnapShortcutQueueLimit = 16;

// Standard US ANSI fallback for physical keycodes before the main-thread
// layout snapshot arrives (or if the active layout lacks Unicode data).
static const char *ansiKeyLabel(uint16_t keycode) {
    switch (keycode) {
        case kVK_ANSI_A: return "A";
        case kVK_ANSI_B: return "B";
        case kVK_ANSI_C: return "C";
        case kVK_ANSI_D: return "D";
        case kVK_ANSI_E: return "E";
        case kVK_ANSI_F: return "F";
        case kVK_ANSI_G: return "G";
        case kVK_ANSI_H: return "H";
        case kVK_ANSI_I: return "I";
        case kVK_ANSI_J: return "J";
        case kVK_ANSI_K: return "K";
        case kVK_ANSI_L: return "L";
        case kVK_ANSI_M: return "M";
        case kVK_ANSI_N: return "N";
        case kVK_ANSI_O: return "O";
        case kVK_ANSI_P: return "P";
        case kVK_ANSI_Q: return "Q";
        case kVK_ANSI_R: return "R";
        case kVK_ANSI_S: return "S";
        case kVK_ANSI_T: return "T";
        case kVK_ANSI_U: return "U";
        case kVK_ANSI_V: return "V";
        case kVK_ANSI_W: return "W";
        case kVK_ANSI_X: return "X";
        case kVK_ANSI_Y: return "Y";
        case kVK_ANSI_Z: return "Z";
        case kVK_ANSI_0: case kVK_ANSI_Keypad0: return "0";
        case kVK_ANSI_1: case kVK_ANSI_Keypad1: return "1";
        case kVK_ANSI_2: case kVK_ANSI_Keypad2: return "2";
        case kVK_ANSI_3: case kVK_ANSI_Keypad3: return "3";
        case kVK_ANSI_4: case kVK_ANSI_Keypad4: return "4";
        case kVK_ANSI_5: case kVK_ANSI_Keypad5: return "5";
        case kVK_ANSI_6: case kVK_ANSI_Keypad6: return "6";
        case kVK_ANSI_7: case kVK_ANSI_Keypad7: return "7";
        case kVK_ANSI_8: case kVK_ANSI_Keypad8: return "8";
        case kVK_ANSI_9: case kVK_ANSI_Keypad9: return "9";
        case kVK_ANSI_Grave: return "`";
        case kVK_ANSI_Minus: case kVK_ANSI_KeypadMinus: return "-";
        case kVK_ANSI_Equal: case kVK_ANSI_KeypadEquals: return "=";
        case kVK_ANSI_LeftBracket: return "[";
        case kVK_ANSI_RightBracket: return "]";
        case kVK_ANSI_Backslash: return "\\";
        case kVK_ANSI_Semicolon: return ";";
        case kVK_ANSI_Quote: return "'";
        case kVK_ANSI_Comma: return ",";
        case kVK_ANSI_Period: case kVK_ANSI_KeypadDecimal: return ".";
        case kVK_ANSI_Slash: case kVK_ANSI_KeypadDivide: return "/";
        case kVK_ANSI_KeypadPlus: return "+";
        case kVK_ANSI_KeypadMultiply: return "*";
        default: return NULL;
    }
}

static BOOL isModifierKeycode(uint16_t keycode) {
    switch (keycode) {
        case kVK_Command:
        case kVK_RightCommand:
        case kVK_Shift:
        case kVK_RightShift:
        case kVK_CapsLock:
        case kVK_Option:
        case kVK_RightOption:
        case kVK_Control:
        case kVK_RightControl:
        case kVK_Function:
            return YES;
        default:
            return NO;
    }
}

static NSString *navigationKeyLabel(uint16_t keycode) {
    switch (keycode) {
        case kVK_Return:
        case kVK_ANSI_KeypadEnter: return @"Return";
        case kVK_Tab: return @"Tab";
        case kVK_Escape: return @"Esc";
        case kVK_Delete: return @"Delete";
        case kVK_ForwardDelete: return @"Fwd Del";
        case kVK_LeftArrow: return @"Left";
        case kVK_RightArrow: return @"Right";
        case kVK_UpArrow: return @"Up";
        case kVK_DownArrow: return @"Down";
        case kVK_Home: return @"Home";
        case kVK_End: return @"End";
        case kVK_PageUp: return @"Page Up";
        case kVK_PageDown: return @"Page Down";
        case kVK_F1: return @"F1";
        case kVK_F2: return @"F2";
        case kVK_F3: return @"F3";
        case kVK_F4: return @"F4";
        case kVK_F5: return @"F5";
        case kVK_F6: return @"F6";
        case kVK_F7: return @"F7";
        case kVK_F8: return @"F8";
        case kVK_F9: return @"F9";
        case kVK_F10: return @"F10";
        case kVK_F11: return @"F11";
        case kVK_F12: return @"F12";
        case kVK_F13: return @"F13";
        case kVK_F14: return @"F14";
        case kVK_F15: return @"F15";
        default: return nil;
    }
}

static NSString *formatAsciiScalar(uint16_t ch) {
    if (ch >= 'a' && ch <= 'z') ch = (uint16_t)(ch - 'a' + 'A');
    if (ch >= 0x21 && ch <= 0x7E) {
        char buf[2] = {(char)ch, '\0'};
        return [NSString stringWithUTF8String:buf];
    }
    return nil;
}

// Pure formatter shared by the live CGEventTap callback and unit tests.
NSString *bluesnap_format_shortcut_event(CGEventFlags flags, uint16_t keycode,
                                         const uint16_t *layoutChars, size_t layoutCount,
                                         const UniChar *unicodeChars, UniCharCount unicodeLen) {
    if (isModifierKeycode(keycode)) return nil;

    BOOL cmd = (flags & kCGEventFlagMaskCommand) != 0;
    BOOL ctrl = (flags & kCGEventFlagMaskControl) != 0;
    BOOL opt = (flags & kCGEventFlagMaskAlternate) != 0;
    BOOL shift = (flags & kCGEventFlagMaskShift) != 0;
    BOOL hasShortcutMod = cmd || ctrl || opt;

    NSString *key = navigationKeyLabel(keycode);
    if (!key) {
        // Ordinary typing (plain or Shift-only) must never be captured.
        if (!hasShortcutMod) return nil;
        if (keycode == kVK_Space) {
            key = @"Space";
        } else {
            if (layoutChars && keycode < layoutCount && layoutChars[keycode] != 0) {
                key = formatAsciiScalar(layoutChars[keycode]);
            }
            if (!key) {
                const char *ansi = ansiKeyLabel(keycode);
                if (ansi) key = [NSString stringWithUTF8String:ansi];
            }
            if (!key && unicodeChars && unicodeLen == 1) {
                key = formatAsciiScalar(unicodeChars[0]);
            }
            if (!key) return nil;
        }
    }

    NSMutableArray<NSString *> *parts = [NSMutableArray arrayWithCapacity:5];
    if (cmd) [parts addObject:@"Cmd"];
    if (ctrl) [parts addObject:@"Ctrl"];
    if (opt) [parts addObject:@"Opt"];
    if (shift) [parts addObject:@"Shift"];
    [parts addObject:key];
    return [parts componentsJoinedByString:@" + "];
}

// Must run on the main thread (TSM/TIS API requirement).
static void snapshotAsciiLayout(uint16_t out[128]) {
    memset(out, 0, sizeof(uint16_t) * 128);
    TISInputSourceRef source = TISCopyCurrentASCIICapableKeyboardLayoutInputSource();
    if (!source) return;
    CFDataRef data = (CFDataRef)TISGetInputSourceProperty(source, kTISPropertyUnicodeKeyLayoutData);
    if (data) {
        const UCKeyboardLayout *layout = (const UCKeyboardLayout *)CFDataGetBytePtr(data);
        if (layout) {
            uint32_t kbdType = LMGetKbdType();
            for (uint16_t code = 0; code < 128; ++code) {
                if (isModifierKeycode(code) || navigationKeyLabel(code) != nil || code == kVK_Space) continue;
                UInt32 deadState = 0;
                UniChar chars[4] = {0};
                UniCharCount count = 0;
                OSStatus err = UCKeyTranslate(
                    layout, code, kUCKeyActionDown, 0, kbdType,
                    kUCKeyTranslateNoDeadKeysMask, &deadState, 4, &count, chars
                );
                if (err == noErr && count == 1 && chars[0] >= 0x21 && chars[0] <= 0x7E) {
                    out[code] = chars[0];
                }
            }
        }
    }
    CFRelease(source);
}

@interface BlueSnapShortcuts : NSObject {
@public
    uint16_t _layout[128];
}
@property(nonatomic, strong) NSCondition *stateLock;
@property(nonatomic, strong) NSMutableArray<NSString *> *queue;
@property(nonatomic) CFMachPortRef tap;
@property(nonatomic) CFRunLoopRef runLoop;
@property(nonatomic) BOOL ready;
@property(nonatomic) BOOL started;
@property(nonatomic) BOOL stopped;
@property(nonatomic) BOOL finished;
@property(nonatomic) BOOL hasLayout;
@end

static CGEventRef shortcutTapCallback(CGEventTapProxy __unused proxy, CGEventType type,
                                      CGEventRef event, void *refcon) {
    BlueSnapShortcuts *monitor = (__bridge BlueSnapShortcuts *)refcon;
    if (type == kCGEventTapDisabledByTimeout || type == kCGEventTapDisabledByUserInput) {
        if (monitor.tap && !monitor.stopped) {
            CGEventTapEnable(monitor.tap, true);
        }
        return event;
    }
    if (type != kCGEventKeyDown || monitor.stopped) return event;

    CGEventFlags flags = CGEventGetFlags(event);
    int64_t rawCode = CGEventGetIntegerValueField(event, kCGKeyboardEventKeycode);
    if (rawCode < 0 || rawCode > 0xFFFF) return event;
    uint16_t keycode = (uint16_t)rawCode;

    UniChar unicode[4] = {0};
    UniCharCount unicodeLen = 0;
    CGEventKeyboardGetUnicodeString(event, 4, &unicodeLen, unicode);

    uint16_t layoutCopy[128];
    BOOL useLayout = NO;
    @synchronized(monitor) {
        if (monitor.hasLayout) {
            memcpy(layoutCopy, monitor->_layout, sizeof(layoutCopy));
            useLayout = YES;
        }
    }

    NSString *label = bluesnap_format_shortcut_event(
        flags, keycode, useLayout ? layoutCopy : NULL, 128, unicode, unicodeLen
    );
    if (label) {
        @synchronized(monitor) {
            if (!monitor.stopped) {
                if (monitor.queue.count >= kBlueSnapShortcutQueueLimit) {
                    [monitor.queue removeObjectAtIndex:0];
                }
                [monitor.queue addObject:label];
            }
        }
    }
    return event;
}

@implementation BlueSnapShortcuts
- (instancetype)init {
    if ((self = [super init])) {
        _stateLock = [NSCondition new];
        _queue = [NSMutableArray arrayWithCapacity:kBlueSnapShortcutQueueLimit];
    }
    return self;
}

- (void)runTapThread {
    @autoreleasepool {
        CFMachPortRef tap = CGEventTapCreate(
            kCGSessionEventTap,
            kCGHeadInsertEventTap,
            kCGEventTapOptionListenOnly,
            CGEventMaskBit(kCGEventKeyDown),
            shortcutTapCallback,
            (__bridge void *)self
        );
        if (!tap) {
            [self.stateLock lock];
            self.ready = YES;
            self.started = NO;
            self.finished = YES;
            [self.stateLock broadcast];
            [self.stateLock unlock];
            return;
        }
        CFRunLoopSourceRef source = CFMachPortCreateRunLoopSource(kCFAllocatorDefault, tap, 0);
        CFRunLoopRef loop = CFRunLoopGetCurrent();
        CFRetain(loop);
        CFRunLoopAddSource(loop, source, kCFRunLoopCommonModes);
        CGEventTapEnable(tap, true);

        [self.stateLock lock];
        self.tap = tap;
        self.runLoop = loop;
        self.ready = YES;
        self.started = !self.stopped;
        [self.stateLock broadcast];
        [self.stateLock unlock];

        while (YES) {
            [self.stateLock lock];
            BOOL stopNow = self.stopped;
            [self.stateLock unlock];
            if (stopNow) break;
            CFRunLoopRunInMode(kCFRunLoopDefaultMode, 0.05, false);
        }

        CGEventTapEnable(tap, false);
        CFRunLoopRemoveSource(loop, source, kCFRunLoopCommonModes);
        CFMachPortInvalidate(tap);
        CFRelease(source);
        CFRelease(tap);

        [self.stateLock lock];
        self.tap = NULL;
        self.runLoop = NULL;
        self.finished = YES;
        [self.stateLock broadcast];
        [self.stateLock unlock];
        CFRelease(loop);
    }
}

- (BOOL)start {
    NSThread *thread = [[NSThread alloc] initWithTarget:self selector:@selector(runTapThread) object:nil];
    thread.name = @"bluesnap.shortcuts";
    [thread start];

    NSDate *deadline = [NSDate dateWithTimeIntervalSinceNow:2.0];
    [self.stateLock lock];
    while (!self.ready && [self.stateLock waitUntilDate:deadline]) {}
    BOOL ok = self.ready && self.started;
    [self.stateLock unlock];
    if (!ok) {
        [self stop];
        return NO;
    }

    // Snapshot the active ASCII-capable layout on the main thread without
    // blocking the recording worker.
    __weak BlueSnapShortcuts *weak = self;
    dispatch_async(dispatch_get_main_queue(), ^{
        BlueSnapShortcuts *strong = weak;
        if (!strong) return;
        uint16_t snapshot[128];
        snapshotAsciiLayout(snapshot);
        @synchronized(strong) {
            memcpy(strong->_layout, snapshot, sizeof(snapshot));
            strong.hasLayout = YES;
        }
    });
    return YES;
}

- (void)stop {
    [self.stateLock lock];
    self.stopped = YES;
    if (self.tap) CGEventTapEnable(self.tap, false);
    if (self.runLoop) CFRunLoopStop(self.runLoop);
    NSDate *deadline = [NSDate dateWithTimeIntervalSinceNow:2.0];
    while (!self.finished && [self.stateLock waitUntilDate:deadline]) {}
    [self.stateLock unlock];
}
@end

bool bluesnap_shortcuts_preflight(void) {
    return CGPreflightListenEventAccess();
}

bool bluesnap_shortcuts_request(void) {
    if (CGPreflightListenEventAccess()) return true;
    return CGRequestListenEventAccess();
}

void *bluesnap_shortcuts_open(void) {
    @autoreleasepool {
        if (!CGPreflightListenEventAccess()) return NULL;
        BlueSnapShortcuts *monitor = [BlueSnapShortcuts new];
        if ([monitor start]) {
            return (__bridge_retained void *)monitor;
        }
        return NULL;
    }
}

int bluesnap_shortcuts_poll(void *handle, char *dst, size_t capacity) {
    if (!handle || !dst || capacity == 0) return 0;
    @autoreleasepool {
        BlueSnapShortcuts *monitor = (__bridge BlueSnapShortcuts *)handle;
        NSString *next = nil;
        @synchronized(monitor) {
            if (monitor.queue.count > 0) {
                next = monitor.queue.firstObject;
                [monitor.queue removeObjectAtIndex:0];
            }
        }
        if (!next) return 0;
        NSData *utf8 = [next dataUsingEncoding:NSUTF8StringEncoding];
        if (!utf8 || utf8.length == 0 || utf8.length > capacity) return 0;
        memcpy(dst, utf8.bytes, utf8.length);
        return (int)utf8.length;
    }
}

void bluesnap_shortcuts_close(void *handle) {
    if (!handle) return;
    @autoreleasepool {
        BlueSnapShortcuts *monitor = (__bridge_transfer BlueSnapShortcuts *)handle;
        [monitor stop];
    }
}
