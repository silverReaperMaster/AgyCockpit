// ARCHITECTURAL DIRECTIVES & GUARDRAILS
// - @file:      hud/src/platform/macos/macos_hud_bridge.m
//
// 1. RESPONSIBILITY:
//    - Native macOS AppKit NSPanel (NSWindowStyleMaskNonactivatingPanel) + CoreGraphics/NSString
//      vector & text bridge compiled under ARC strictly on `target_os = "macos"`.
// 2. SCOPE & BOUNDARIES:
//    - Allows:    AppKit, CoreGraphics, Foundation, dispatch (GCD)
//    - Prohibits: Network I/O, background polling timers, stealing focus from active apps
// 3. INVARIANTS & CONSTRAINTS:
//    - Enforce `canBecomeKeyWindow = NO`, `canBecomeMainWindow = NO`, `acceptsFirstMouse = YES`,
//      and `0 Hz` idle redraw (repaint strictly via `setNeedsDisplay:YES` from GCD wakeups or input).
// 4. DATA & MUTABILITY:
//    - Owns the main-thread `AgyHudPanel` and `AgyHudView` instances; all state lives in Rust.
// 5. VERIFICATION & SIGN-OFF:
//    - Compiled with `clang -fobjc-arc -O2 -Wall -Wextra` via `hud/build.rs` on macOS arm64.

#import <AppKit/AppKit.h>
#import <CoreGraphics/CoreGraphics.h>
#import <Foundation/Foundation.h>
#import <dispatch/dispatch.h>
#include <stdint.h>
#include <stdbool.h>

// Rust callbacks invoked strictly on the macOS main thread.
extern void agy_macos_on_draw(void *cg_ctx, int32_t width, int32_t height);
extern void agy_macos_on_mouse_down(int32_t x, int32_t y, int32_t screen_x, int32_t screen_y);
extern void agy_macos_on_mouse_drag(int32_t screen_x, int32_t screen_y);
extern void agy_macos_on_mouse_up(int32_t x, int32_t y, int32_t screen_x, int32_t screen_y);
extern void agy_macos_on_mouse_move(int32_t x, int32_t y);
extern void agy_macos_on_mouse_exit(void);
extern void agy_macos_on_right_click(int32_t x, int32_t y);
extern void agy_macos_on_scroll(int32_t delta_y);
extern void agy_macos_on_refresh(void);
extern void agy_macos_on_menu_action(int32_t action_id);
extern void agy_macos_on_hotswap_quit(void);

@interface AgyHudPanel : NSPanel
@end

@implementation AgyHudPanel
- (BOOL)canBecomeKeyWindow {
    return NO;
}
- (BOOL)canBecomeMainWindow {
    return NO;
}
@end

@interface AgyMenuTarget : NSObject
- (void)handleMenuItem:(NSMenuItem *)sender;
@end

@implementation AgyMenuTarget
- (void)handleMenuItem:(NSMenuItem *)sender {
    agy_macos_on_menu_action((int32_t)sender.tag);
}
@end

@interface AgyHudView : NSView
@property (nonatomic, strong) NSTrackingArea *hoverArea;
@end

@implementation AgyHudView
- (BOOL)isFlipped {
    return YES;
}

- (BOOL)isOpaque {
    return NO;
}

- (BOOL)acceptsFirstMouse:(NSEvent *)event {
    (void)event;
    return YES;
}

- (void)updateTrackingAreas {
    [super updateTrackingAreas];
    if (self.hoverArea != nil) {
        [self removeTrackingArea:self.hoverArea];
    }
    NSTrackingAreaOptions opts = NSTrackingMouseMoved |
                                 NSTrackingMouseEnteredAndExited |
                                 NSTrackingActiveAlways |
                                 NSTrackingInVisibleRect;
    self.hoverArea = [[NSTrackingArea alloc] initWithRect:self.bounds
                                                  options:opts
                                                    owner:self
                                                 userInfo:nil];
    [self addTrackingArea:self.hoverArea];
}

- (void)drawRect:(NSRect)dirtyRect {
    (void)dirtyRect;
    NSGraphicsContext *nsCtx = [NSGraphicsContext currentContext];
    if (!nsCtx) {
        return;
    }
    CGContextRef cg = [nsCtx CGContext];
    CGContextSaveGState(cg);
    CGContextClearRect(cg, self.bounds);
    agy_macos_on_draw((void *)cg, (int32_t)llround(self.bounds.size.width),
                      (int32_t)llround(self.bounds.size.height));
    CGContextRestoreGState(cg);
}

static void screen_point_top_left(int32_t *out_x, int32_t *out_y) {
    NSPoint loc = [NSEvent mouseLocation];
    NSScreen *primary = [[NSScreen screens] firstObject];
    CGFloat primaryH = primary ? primary.frame.size.height : 1080.0;
    *out_x = (int32_t)llround(loc.x);
    *out_y = (int32_t)llround(primaryH - loc.y);
}

- (void)mouseDown:(NSEvent *)event {
    NSPoint pt = [self convertPoint:event.locationInWindow fromView:nil];
    int32_t sx = 0, sy = 0;
    screen_point_top_left(&sx, &sy);
    agy_macos_on_mouse_down((int32_t)llround(pt.x), (int32_t)llround(pt.y), sx, sy);
}

- (void)mouseDragged:(NSEvent *)event {
    (void)event;
    int32_t sx = 0, sy = 0;
    screen_point_top_left(&sx, &sy);
    agy_macos_on_mouse_drag(sx, sy);
}

- (void)mouseUp:(NSEvent *)event {
    NSPoint pt = [self convertPoint:event.locationInWindow fromView:nil];
    int32_t sx = 0, sy = 0;
    screen_point_top_left(&sx, &sy);
    agy_macos_on_mouse_up((int32_t)llround(pt.x), (int32_t)llround(pt.y), sx, sy);
}

- (void)mouseMoved:(NSEvent *)event {
    NSPoint pt = [self convertPoint:event.locationInWindow fromView:nil];
    agy_macos_on_mouse_move((int32_t)llround(pt.x), (int32_t)llround(pt.y));
}

- (void)mouseExited:(NSEvent *)event {
    (void)event;
    agy_macos_on_mouse_exit();
}

- (void)rightMouseUp:(NSEvent *)event {
    NSPoint pt = [self convertPoint:event.locationInWindow fromView:nil];
    agy_macos_on_right_click((int32_t)llround(pt.x), (int32_t)llround(pt.y));
}

- (void)scrollWheel:(NSEvent *)event {
    CGFloat dy = event.scrollingDeltaY;
    if (dy > 0.5) {
        agy_macos_on_scroll(-1);
    } else if (dy < -0.5) {
        agy_macos_on_scroll(1);
    }
}
@end

static AgyHudPanel *g_panel = nil;
static AgyHudView *g_view = nil;
static AgyMenuTarget *g_menu_target = nil;

static CGFloat primary_screen_height(void) {
    NSScreen *primary = [[NSScreen screens] firstObject];
    return primary ? primary.frame.size.height : 1080.0;
}

void agy_macos_get_primary_work_area(int32_t *left, int32_t *top, int32_t *right, int32_t *bottom) {
    @autoreleasepool {
        NSScreen *screen = [NSScreen mainScreen];
        if (!screen) {
            screen = [[NSScreen screens] firstObject];
        }
        if (!screen) {
            *left = 0; *top = 25; *right = 1440; *bottom = 900;
            return;
        }
        CGFloat ph = primary_screen_height();
        NSRect vf = screen.visibleFrame;
        *left = (int32_t)llround(vf.origin.x);
        *right = (int32_t)llround(vf.origin.x + vf.size.width);
        *top = (int32_t)llround(ph - (vf.origin.y + vf.size.height));
        *bottom = (int32_t)llround(ph - vf.origin.y);
    }
}

uintptr_t agy_macos_init_panel(int32_t x, int32_t y, int32_t w, int32_t h) {
    @autoreleasepool {
        NSApplication *app = [NSApplication sharedApplication];
        [app setActivationPolicy:NSApplicationActivationPolicyAccessory];
        [app finishLaunching];

        CGFloat ph = primary_screen_height();
        NSRect frame = NSMakeRect((CGFloat)x, ph - (CGFloat)(y + h), (CGFloat)w, (CGFloat)h);

        NSWindowStyleMask mask = NSWindowStyleMaskNonactivatingPanel | NSWindowStyleMaskBorderless;
        AgyHudPanel *panel = [[AgyHudPanel alloc] initWithContentRect:frame
                                                            styleMask:mask
                                                              backing:NSBackingStoreBuffered
                                                                defer:NO];
        [panel setFloatingPanel:YES];
        [panel setBecomesKeyOnlyIfNeeded:YES];
        [panel setHidesOnDeactivate:NO];
        [panel setLevel:NSFloatingWindowLevel];
        [panel setOpaque:NO];
        [panel setBackgroundColor:[NSColor clearColor]];
        [panel setHasShadow:NO];
        [panel setIgnoresMouseEvents:NO];
        [panel setAcceptsMouseMovedEvents:YES];
        [panel setCollectionBehavior:NSWindowCollectionBehaviorCanJoinAllSpaces |
                                     NSWindowCollectionBehaviorFullScreenAuxiliary |
                                     NSWindowCollectionBehaviorStationary];

        AgyHudView *view = [[AgyHudView alloc] initWithFrame:NSMakeRect(0, 0, (CGFloat)w, (CGFloat)h)];
        [panel setContentView:view];
        [panel orderFrontRegardless];

        g_panel = panel;
        g_view = view;
        g_menu_target = [[AgyMenuTarget alloc] init];
        return (uintptr_t)(__bridge void *)panel;
    }
}

void agy_macos_set_frame(int32_t x, int32_t y, int32_t w, int32_t h, bool visible) {
    @autoreleasepool {
        if (!g_panel || !g_view) {
            return;
        }
        CGFloat ph = primary_screen_height();
        NSRect frame = NSMakeRect((CGFloat)x, ph - (CGFloat)(y + h), (CGFloat)w, (CGFloat)h);
        [g_panel setFrame:frame display:NO];
        [g_view setFrame:NSMakeRect(0, 0, (CGFloat)w, (CGFloat)h)];
        if (visible) {
            if (![g_panel isVisible]) {
                [g_panel orderFrontRegardless];
            }
            [g_view setNeedsDisplay:YES];
        } else if ([g_panel isVisible]) {
            [g_panel orderOut:nil];
        }
    }
}

void agy_macos_set_needs_display(void) {
    @autoreleasepool {
        if (g_view) {
            [g_view setNeedsDisplay:YES];
        }
    }
}

void agy_macos_set_tooltip(const uint8_t *utf8, size_t len) {
    @autoreleasepool {
        if (!g_view) {
            return;
        }
        if (!utf8 || len == 0) {
            [g_view setToolTip:nil];
            return;
        }
        NSString *tip = [[NSString alloc] initWithBytes:utf8 length:len encoding:NSUTF8StringEncoding];
        [g_view setToolTip:tip];
    }
}

void agy_macos_show_context_menu(int32_t x, int32_t y, bool minimized) {
    @autoreleasepool {
        if (!g_view || !g_menu_target) {
            return;
        }
        NSMenu *menu = [[NSMenu alloc] initWithTitle:@"AgyCockpit"];
        NSMenuItem *toggle = [[NSMenuItem alloc] initWithTitle:(minimized ? @"Expand HUD Bar" : @"Collapse to Compact Pill")
                                                        action:@selector(handleMenuItem:)
                                                 keyEquivalent:@""];
        toggle.tag = 1;
        toggle.target = g_menu_target;
        [menu addItem:toggle];

        NSMenuItem *reset = [[NSMenuItem alloc] initWithTitle:@"Reset HUD Position"
                                                       action:@selector(handleMenuItem:)
                                                keyEquivalent:@""];
        reset.tag = 2;
        reset.target = g_menu_target;
        [menu addItem:reset];

        [menu addItem:[NSMenuItem separatorItem]];

        NSMenuItem *quit = [[NSMenuItem alloc] initWithTitle:@"Quit AgyCockpit HUD"
                                                      action:@selector(handleMenuItem:)
                                               keyEquivalent:@""];
        quit.tag = 3;
        quit.target = g_menu_target;
        [menu addItem:quit];

        [menu popUpMenuPositioningItem:nil atLocation:NSMakePoint((CGFloat)x, (CGFloat)y) inView:g_view];
    }
}

void agy_macos_copy_clipboard(const uint8_t *utf8, size_t len) {
    @autoreleasepool {
        if (!utf8 || len == 0) {
            return;
        }
        NSString *text = [[NSString alloc] initWithBytes:utf8 length:len encoding:NSUTF8StringEncoding];
        if (text) {
            NSPasteboard *pb = [NSPasteboard generalPasteboard];
            [pb clearContents];
            [pb setString:text forType:NSPasteboardTypeString];
        }
    }
}

bool agy_macos_capture_view_png(const uint8_t *path_utf8, size_t path_len) {
    @autoreleasepool {
        if (!g_view || !path_utf8 || path_len == 0) {
            return false;
        }
        NSString *path = [[NSString alloc] initWithBytes:path_utf8 length:path_len encoding:NSUTF8StringEncoding];
        if (!path) {
            return false;
        }
        [g_view displayIfNeeded];
        NSRect bounds = g_view.bounds;
        NSBitmapImageRep *rep = [g_view bitmapImageRepForCachingDisplayInRect:bounds];
        if (!rep) {
            return false;
        }
        [g_view cacheDisplayInRect:bounds toBitmapImageRep:rep];
        NSData *png = [rep representationUsingType:NSBitmapImageFileTypePNG properties:@{}];
        if (!png) {
            return false;
        }
        return [png writeToFile:path atomically:YES];
    }
}

void agy_macos_run_event_loop(void) {
    @autoreleasepool {
        [[NSApplication sharedApplication] run];
    }
}

void agy_macos_dispatch_refresh(void) {
    dispatch_async(dispatch_get_main_queue(), ^{
        agy_macos_on_refresh();
    });
}

void agy_macos_dispatch_quit(void) {
    dispatch_async(dispatch_get_main_queue(), ^{
        [[NSApplication sharedApplication] stop:nil];
        NSEvent *wake = [NSEvent otherEventWithType:NSEventTypeApplicationDefined
                                           location:NSZeroPoint
                                      modifierFlags:0
                                          timestamp:0
                                       windowNumber:0
                                            context:nil
                                            subtype:0
                                              data1:0
                                              data2:0];
        [[NSApplication sharedApplication] postEvent:wake atStart:YES];
    });
}

void agy_macos_dispatch_hotswap(void) {
    dispatch_async(dispatch_get_main_queue(), ^{
        agy_macos_on_hotswap_quit();
        agy_macos_dispatch_quit();
    });
}

void agy_macos_schedule_after_ms(uint64_t delay_ms, void (*cb)(void)) {
    dispatch_after(dispatch_time(DISPATCH_TIME_NOW, (int64_t)(delay_ms * NSEC_PER_MSEC)),
                   dispatch_get_main_queue(), ^{
        if (cb) {
            cb();
        }
    });
}

// --- CoreGraphics + AppKit Text Drawing Primitives ---

void agy_cg_fill_rect(void *ctx_ptr, float x, float y, float w, float h,
                      float r, float g, float b, float a) {
    CGContextRef ctx = (CGContextRef)ctx_ptr;
    CGContextSetRGBFillColor(ctx, r, g, b, a);
    CGContextFillRect(ctx, CGRectMake(x, y, w, h));
}

void agy_cg_fill_rounded_rect(void *ctx_ptr, float x, float y, float w, float h, float radius,
                              float r, float g, float b, float a) {
    CGContextRef ctx = (CGContextRef)ctx_ptr;
    CGFloat maxR = fmin(w, h) * 0.5;
    CGFloat rad = fmin((CGFloat)radius, maxR);
    CGPathRef path = CGPathCreateWithRoundedRect(CGRectMake(x, y, w, h), rad, rad, NULL);
    CGContextSetRGBFillColor(ctx, r, g, b, a);
    CGContextAddPath(ctx, path);
    CGContextFillPath(ctx);
    CGPathRelease(path);
}

void agy_cg_stroke_rounded_rect(void *ctx_ptr, float x, float y, float w, float h, float radius,
                                float r, float g, float b, float a, float stroke_w) {
    CGContextRef ctx = (CGContextRef)ctx_ptr;
    CGFloat inset = stroke_w * 0.5;
    CGRect rect = CGRectInset(CGRectMake(x, y, w, h), inset, inset);
    if (rect.size.width <= 0 || rect.size.height <= 0) {
        return;
    }
    CGFloat maxR = fmin(rect.size.width, rect.size.height) * 0.5;
    CGFloat rad = fmin((CGFloat)radius, maxR);
    CGPathRef path = CGPathCreateWithRoundedRect(rect, rad, rad, NULL);
    CGContextSetRGBStrokeColor(ctx, r, g, b, a);
    CGContextSetLineWidth(ctx, stroke_w);
    CGContextAddPath(ctx, path);
    CGContextStrokePath(ctx);
    CGPathRelease(path);
}

void agy_cg_fill_ellipse(void *ctx_ptr, float cx, float cy, float rx, float ry,
                         float r, float g, float b, float a) {
    CGContextRef ctx = (CGContextRef)ctx_ptr;
    CGContextSetRGBFillColor(ctx, r, g, b, a);
    CGContextFillEllipseInRect(ctx, CGRectMake(cx - rx, cy - ry, rx * 2.0, ry * 2.0));
}

void agy_cg_draw_line(void *ctx_ptr, float x1, float y1, float x2, float y2,
                      float r, float g, float b, float a, float width) {
    CGContextRef ctx = (CGContextRef)ctx_ptr;
    CGContextSetRGBStrokeColor(ctx, r, g, b, a);
    CGContextSetLineWidth(ctx, width);
    CGContextSetLineCap(ctx, kCGLineCapRound);
    CGContextBeginPath(ctx);
    CGContextMoveToPoint(ctx, x1, y1);
    CGContextAddLineToPoint(ctx, x2, y2);
    CGContextStrokePath(ctx);
}

void agy_cg_draw_text(void *ctx_ptr, float x, float y, float w, float h,
                      const uint8_t *utf8, size_t len,
                      int32_t style_id, float r, float g, float b, float a,
                      int32_t align_id, int32_t valign_id, bool wrap, bool ellipsis) {
    (void)ctx_ptr;
    @autoreleasepool {
        if (!utf8 || len == 0 || w <= 0 || h <= 0) {
            return;
        }
        NSString *str = [[NSString alloc] initWithBytes:utf8 length:len encoding:NSUTF8StringEncoding];
        if (!str) {
            return;
        }
        NSFont *font = nil;
        bool strike = false;
        switch (style_id) {
            case 1: // Bold
                font = [NSFont systemFontOfSize:11.5 weight:NSFontWeightSemibold];
                break;
            case 2: // Title
                font = [NSFont systemFontOfSize:12.5 weight:NSFontWeightBold];
                break;
            case 3: // Strike
                font = [NSFont systemFontOfSize:11.0 weight:NSFontWeightRegular];
                strike = true;
                break;
            default: // Small
                font = [NSFont systemFontOfSize:11.0 weight:NSFontWeightRegular];
                break;
        }

        NSMutableParagraphStyle *para = [[NSMutableParagraphStyle alloc] init];
        if (align_id == 1) {
            para.alignment = NSTextAlignmentCenter;
        } else if (align_id == 2) {
            para.alignment = NSTextAlignmentRight;
        } else {
            para.alignment = NSTextAlignmentLeft;
        }
        if (wrap) {
            para.lineBreakMode = ellipsis ? NSLineBreakByTruncatingTail : NSLineBreakByWordWrapping;
        } else {
            para.lineBreakMode = ellipsis ? NSLineBreakByTruncatingTail : NSLineBreakByClipping;
        }

        NSColor *col = [NSColor colorWithSRGBRed:r green:g blue:b alpha:a];
        NSMutableDictionary *attrs = [NSMutableDictionary dictionaryWithObjectsAndKeys:
            font, NSFontAttributeName,
            col, NSForegroundColorAttributeName,
            para, NSParagraphStyleAttributeName,
            nil];
        if (strike) {
            attrs[NSStrikethroughStyleAttributeName] = @(NSUnderlineStyleSingle);
        }

        NSStringDrawingOptions opts = NSStringDrawingUsesLineFragmentOrigin |
                                      NSStringDrawingTruncatesLastVisibleLine;

        NSRect drawRect = NSMakeRect(x, y, w, h);
        if (valign_id == 1) { // Center vertically
            CGFloat textH;
            if (wrap) {
                NSRect measured = [str boundingRectWithSize:NSMakeSize(w, h)
                                                    options:opts
                                                 attributes:attrs
                                                    context:nil];
                textH = fmin(ceil(measured.size.height), h);
            } else {
                NSSize sz = [str sizeWithAttributes:attrs];
                textH = fmin(ceil(sz.height), h);
            }
            CGFloat dy = floor((h - textH) * 0.5);
            drawRect = NSMakeRect(x, y + dy, w, textH);
        } else if (!wrap) {
            NSSize sz = [str sizeWithAttributes:attrs];
            drawRect = NSMakeRect(x, y, w, fmin(ceil(sz.height), h));
        }
        [str drawWithRect:drawRect options:opts attributes:attrs context:nil];
    }
}
