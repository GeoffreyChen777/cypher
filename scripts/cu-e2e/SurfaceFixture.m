// Disposable, inactive AppKit target. Commands are files in the private
// working directory, never keystrokes, URL handlers or accessibility clicks.
#import <Cocoa/Cocoa.h>

@interface Fixture : NSObject <NSApplicationDelegate>
@end
@implementation Fixture {
    NSWindow *host, *sheet, *other;
    NSWindow *dialog;
    NSPopover *popover;
    NSTextField *field;
    unsigned activations, wrong, confirms, permissionClicks, searches, downs, ups;
    NSString *mode;
    pid_t parent;
}

- (void)wrong:(id)sender { wrong++; }
- (void)choice:(id)sender { permissionClicks++; }
- (void)confirm:(id)sender { confirms++; }
- (void)search:(id)sender { searches++; }

- (NSButton *)button:(NSString *)title view:(NSView *)view y:(int)y action:(SEL)action {
    NSButton *button = [NSButton buttonWithTitle:title target:self action:action];
    button.frame = NSMakeRect(15,y,260,32);
    [view addSubview:button];
    return button;
}

- (NSWindow *)window:(Class)cls {
    NSWindow *w = [[cls alloc] initWithContentRect:NSMakeRect(52,70,410,250)
        styleMask:NSWindowStyleMaskTitled backing:NSBackingStoreBuffered defer:NO];
    w.releasedWhenClosed = NO;
    w.ignoresMouseEvents = YES;
    w.restorable = NO;
    w.animationBehavior = NSWindowAnimationBehaviorNone;
    w.title = @"Local fixture";
    return w;
}

- (void)configure:(NSString *)command {
    if (sheet) [host endSheet:sheet];
    [sheet orderOut:nil];
    [other orderOut:nil];
    [dialog orderOut:nil];
    [popover close];
    sheet = other = dialog = nil;
    popover = nil;
    mode = command;
    if ([mode isEqual:@"ordinary"] || [mode isEqual:@"permission"] || [mode isEqual:@"pointer"]) {
        if ([mode isEqual:@"pointer"]) {
            other = [self window:NSWindow.class];
            [self button:@"Sibling trap" view:other.contentView y:100 action:@selector(wrong:)];
            [other orderBack:nil];
        }
        sheet = [self window:NSWindow.class];
        [sheet setContentSize:NSMakeSize(300,130)];
        if ([mode isEqual:@"permission"]) {
            [self button:@"稍后再说" view:sheet.contentView y:30 action:@selector(choice:)];
            [self button:@"开启通知" view:sheet.contentView y:75 action:@selector(choice:)];
        } else {
            [self button:@"Confirm quantity" view:sheet.contentView y:45 action:@selector(confirm:)];
        }
        [host beginSheet:sheet completionHandler:nil];
    } else if ([mode isEqual:@"dialog"] || [mode isEqual:@"ambiguous"]) {
        if ([mode isEqual:@"ambiguous"]) {
            other = [self window:NSWindow.class];
            [other setAccessibilitySubrole:NSAccessibilityDialogSubrole];
            [other setAccessibilityModal:YES];
            [self button:@"Sibling trap" view:other.contentView y:100 action:@selector(wrong:)];
            [other orderBack:nil];
        }
        dialog = [self window:NSWindow.class];
        [dialog setAccessibilitySubrole:NSAccessibilityDialogSubrole];
        [dialog setAccessibilityModal:YES];
        [self button:@"Confirm dialog" view:dialog.contentView y:45 action:@selector(confirm:)];
        [dialog orderBack:nil];
        [dialog makeKeyWindow]; // application-local; never order front or activate
    } else if ([mode isEqual:@"popover"]) {
        popover = [NSPopover new];
        popover.animates = NO;
        NSViewController *vc = [NSViewController new];
        vc.view = [[NSView alloc] initWithFrame:NSMakeRect(0,0,300,120)];
        [self button:@"Confirm popover" view:vc.view y:40 action:@selector(confirm:)];
        popover.contentViewController = vc;
        [popover showRelativeToRect:field.bounds ofView:field preferredEdge:NSRectEdgeMaxX];
        popover.contentViewController.view.window.ignoresMouseEvents = YES;
    } else if ([mode isEqual:@"multi"]) {
        other = [self window:NSWindow.class];
        [self button:@"Sibling trap" view:other.contentView y:45 action:@selector(wrong:)];
        [other orderBack:nil];
    } else if ([mode isEqual:@"ready"]) {
        [host makeFirstResponder:field];
    }
}

- (void)tick {
    if (parent <= 1 || getppid() != parent || activations || NSApp.active) _exit(3);
    NSString *command = [NSString stringWithContentsOfFile:@"command" encoding:NSUTF8StringEncoding error:nil];
    if (command.length && ![command isEqual:mode]) [self configure:command];
    NSWindow *child = sheet ?: dialog ?: popover.contentViewController.view.window ?: other;
    NSDictionary *receipt = @{@"pid":@(getpid()), @"mode":mode, @"window":@(host.windowNumber),
        @"child":@(child.windowNumber), @"activations":@(activations), @"interrupted":@NO,
        @"wrong":@(wrong), @"confirms":@(confirms), @"permissionClicks":@(permissionClicks),
        @"downs":@(downs), @"ups":@(ups),
        @"searches":@(searches), @"query":field.stringValue};
    [[NSJSONSerialization dataWithJSONObject:receipt options:0 error:nil]
        writeToFile:@"state.json" atomically:YES];
}

- (void)applicationDidBecomeActive:(NSNotification *)note { activations++; }
- (void)applicationDidFinishLaunching:(NSNotification *)note {
    parent = getppid();
    host = [self window:NSWindow.class];
    field = [[NSTextField alloc] initWithFrame:NSMakeRect(20,25,290,32)];
    field.target = self;
    field.action = @selector(search:);
    [host.contentView addSubview:field];
    [self button:@"Parent trap" view:host.contentView y:155 action:@selector(wrong:)];
    [host orderBack:nil];
    [self configure:@"ordinary"];
    [NSEvent addLocalMonitorForEventsMatchingMask:NSEventMaskLeftMouseDown|NSEventMaskLeftMouseUp|
        NSEventMaskKeyDown|NSEventMaskKeyUp handler:^NSEvent *(NSEvent *event) {
            if (event.type == NSEventTypeKeyDown || event.type == NSEventTypeKeyUp) {
                if (![self->mode isEqual:@"ready"] || event.window != self->host) self->wrong++;
            } else if ([self->mode isEqual:@"pointer"] && event.window == self->sheet) {
                if (event.type == NSEventTypeLeftMouseDown) self->downs++;
                else self->ups++;
            } else self->wrong++;
            return event;
        }];
    [NSTimer scheduledTimerWithTimeInterval:0.04 repeats:YES block:^(NSTimer *timer) { [self tick]; }];
}
@end

int main(void) {
    @autoreleasepool {
        NSApplication *app = NSApplication.sharedApplication;
        if (![app setActivationPolicy:NSApplicationActivationPolicyProhibited]) return 2;
        __attribute__((objc_precise_lifetime)) Fixture *delegate = [Fixture new];
        app.delegate = delegate;
        [app run];
    }
}
