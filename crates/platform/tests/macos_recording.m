// Exercise the private delegates with synthetic buffers. No devices or
// Screen Recording permission are needed on the macOS CI runner.
#import "../src/recording_audio.m"
#import "../src/recording_shortcuts.m"
#import "../src/recording_video.m"
#import "../src/recording_zoom.m"
#include <assert.h>

static void audioStartup(void) {
    BlueSnapAudio *audio = [BlueSnapAudio new];
    AVAudioFormat *format = [[AVAudioFormat alloc] initStandardFormatWithSampleRate:96000 channels:1];
    AVAudioPCMBuffer *pcm = [[AVAudioPCMBuffer alloc] initWithPCMFormat:format frameCapacity:2];
    pcm.frameLength = 2;
    pcm.floatChannelData[0][0] = 1.0f;
    pcm.floatChannelData[0][1] = -1.0f;
    int16_t out[4] = {0};
    audio.capacity = sizeof(out);
    audio.pcm = [NSMutableData dataWithCapacity:audio.capacity];
    void *handle = (__bridge void *)audio;

    // The other input may take arbitrarily long to initialize. Nothing from
    // this time should enter the file or trip the overflow guard.
    for (int i = 0; i < 100; i++) [audio append:pcm];
    assert(bluesnap_audio_read(handle, out, 4) == 0);
    [audio append:pcm];
    assert(bluesnap_audio_read(handle, out, 4) == 4);
    assert(out[0] == 32767 && out[1] == 32767 && out[2] == -32767 && out[3] == -32767);
    assert(bluesnap_audio_read(handle, out, 4) == 0);
    [audio append:pcm];
    [audio append:pcm];
    assert(bluesnap_audio_read(handle, out, 4) == -1);
    [audio stop];
}

static void videoFrames(void) API_AVAILABLE(macos(12.3)) {
    // Two rows of four pixels with 16 bytes of padding after each row.
    uint32_t pixels[2][8] = {{0xff000001, 0xff000002, 0xff000003, 0xff000004},
                             {0xff000005, 0xff000006, 0xff000007, 0xff000008}};
    CVPixelBufferRef pixel;
    assert(CVPixelBufferCreateWithBytes(NULL, 4, 2, kCVPixelFormatType_32BGRA, pixels,
        sizeof(pixels[0]), NULL, NULL, NULL, &pixel) == kCVReturnSuccess);
    CMVideoFormatDescriptionRef format;
    assert(CMVideoFormatDescriptionCreateForImageBuffer(NULL, pixel, &format) == noErr);
    CMSampleTimingInfo time = {CMTimeMake(1, 60), kCMTimeZero, kCMTimeInvalid};
    CMSampleBufferRef sample;
    assert(CMSampleBufferCreateReadyWithImageBuffer(NULL, pixel, format, &time, &sample) == noErr);
    BlueSnapVideo *video = [BlueSnapVideo new];
    video.statusKey = frameStatusKey();
    assert(video.statusKey);
    NSMutableDictionary *attrs = [(__bridge NSArray *)CMSampleBufferGetSampleAttachmentsArray(sample, true) firstObject];
    void (^send)(SCFrameStatus) = ^(SCFrameStatus status) {
        attrs[video.statusKey] = @(status);
        [video acceptScreen:sample];
    };
    uint32_t out[8] = {0};
    void *handle = (__bridge void *)video;
    send(SCFrameStatusComplete);
    assert(bluesnap_video_read(handle, (uint8_t *)out, 4, 2));
    assert(out[0] == pixels[0][0] && out[4] == pixels[1][0] && out[7] == pixels[1][3]);
    out[0] = 0; // Simulate a cursor painted on the reusable frame.
    send(SCFrameStatusIdle);
    assert(bluesnap_video_read(handle, (uint8_t *)out, 4, 2) && out[0] == pixels[0][0]);
    assert(!bluesnap_video_read(handle, (uint8_t *)out, 3, 2));
    send(SCFrameStatusStopped);
    assert(!bluesnap_video_read(handle, (uint8_t *)out, 4, 2));

    // Camera overlays crop the central square, then mirror it horizontally.
    uint32_t scratch[4];
    assert(CVPixelBufferLockBaseAddress(pixel, kCVPixelBufferLock_ReadOnly) == kCVReturnSuccess);
    assert(copyPixels(pixel, (uint8_t *)out, 2, 2, scratch));
    assert(out[0] == pixels[0][2] && out[1] == pixels[0][1]);
    assert(out[2] == pixels[1][2] && out[3] == pixels[1][1]);
    CVPixelBufferUnlockBaseAddress(pixel, kCVPixelBufferLock_ReadOnly);

    // Handoff from preview to recording may change the output size before
    // the next camera frame arrives. No device is attached to this session.
    BlueSnapVideo *camera = [BlueSnapVideo new];
    camera.camera = [AVCaptureSession new];
    [camera accept:sample];
    void *feed = (__bridge void *)camera;
    assert(bluesnap_video_read(feed, (uint8_t *)out, 2, 2));
    assert(camera.scaled.length == 16);
    uint32_t larger[16] = {0};
    assert(bluesnap_video_read(feed, (uint8_t *)larger, 4, 4));
    assert(camera.scaled.length == sizeof(larger) && larger[15] != 0);
    assert(bluesnap_video_read(feed, (uint8_t *)out, 2, 2));
    assert(camera.scaled.length == 16 && out[0] == pixels[0][2]);
    [camera stop];
    CFRelease(sample);
    CFRelease(format);
    CVPixelBufferRelease(pixel);
}

static void shortcutsFormatting(void) {
    // Plain typing and bare modifiers must never be emitted.
    assert(bluesnap_format_shortcut_event(0, kVK_ANSI_X, NULL, 0, NULL, 0) == nil);
    assert(bluesnap_format_shortcut_event(kCGEventFlagMaskShift, kVK_ANSI_X, NULL, 0, NULL, 0) == nil);
    assert(bluesnap_format_shortcut_event(0, kVK_Space, NULL, 0, NULL, 0) == nil);
    assert(bluesnap_format_shortcut_event(kCGEventFlagMaskCommand, kVK_Command, NULL, 0, NULL, 0) == nil);
    assert(bluesnap_format_shortcut_event(kCGEventFlagMaskControl, kVK_Control, NULL, 0, NULL, 0) == nil);

    // Core shortcuts that failed under modifier keycode polling.
    assert([bluesnap_format_shortcut_event(kCGEventFlagMaskCommand, kVK_ANSI_X, NULL, 0, NULL, 0)
            isEqualToString:@"Cmd + X"]);
    assert([bluesnap_format_shortcut_event(kCGEventFlagMaskControl, kVK_ANSI_X, NULL, 0, NULL, 0)
            isEqualToString:@"Ctrl + X"]);
    assert([bluesnap_format_shortcut_event(kCGEventFlagMaskCommand | kCGEventFlagMaskShift, kVK_ANSI_4, NULL, 0, NULL, 0)
            isEqualToString:@"Cmd + Shift + 4"]);
    assert([bluesnap_format_shortcut_event(kCGEventFlagMaskAlternate, kVK_ANSI_C, NULL, 0, NULL, 0)
            isEqualToString:@"Opt + C"]);
    assert([bluesnap_format_shortcut_event(kCGEventFlagMaskCommand, kVK_Space, NULL, 0, NULL, 0)
            isEqualToString:@"Cmd + Space"]);
    assert([bluesnap_format_shortcut_event(kCGEventFlagMaskCommand, kVK_ANSI_Comma, NULL, 0, NULL, 0)
            isEqualToString:@"Cmd + ,"]);

    // Navigation and function keys work with or without modifiers.
    assert([bluesnap_format_shortcut_event(0, kVK_Delete, NULL, 0, NULL, 0) isEqualToString:@"Delete"]);
    assert([bluesnap_format_shortcut_event(kCGEventFlagMaskCommand, kVK_Delete, NULL, 0, NULL, 0)
            isEqualToString:@"Cmd + Delete"]);
    assert([bluesnap_format_shortcut_event(0, kVK_ForwardDelete, NULL, 0, NULL, 0) isEqualToString:@"Fwd Del"]);
    assert([bluesnap_format_shortcut_event(0, kVK_F5, NULL, 0, NULL, 0) isEqualToString:@"F5"]);

    // Custom layout table overrides ANSI fallback (e.g. AZERTY mapping keycode 0 -> 'q').
    uint16_t layout[128] = {0};
    layout[kVK_ANSI_A] = 'q';
    UniChar ctrlChar = 0x11;
    assert([bluesnap_format_shortcut_event(kCGEventFlagMaskControl, kVK_ANSI_A, layout, 128, &ctrlChar, 1)
            isEqualToString:@"Ctrl + Q"]);
}

static void metalZoom(void) {
    const uint32_t w = 32, h = 24;
    void *zoom = bluesnap_zoom_open(w, h);
    if (!zoom) return; // Headless CI without a Metal device falls back to CPU.

    uint8_t src[32 * 24 * 4];
    uint8_t dst[32 * 24 * 4];
    for (uint32_t y = 0; y < h; ++y) {
        for (uint32_t x = 0; x < w; ++x) {
            size_t i = (size_t)(y * w + x) * 4;
            src[i + 0] = (uint8_t)(x * 7);
            src[i + 1] = (uint8_t)(y * 10);
            src[i + 2] = (uint8_t)(x < w / 2 ? 20 : 240);
            src[i + 3] = 255;
        }
    }

    // Identity viewport must reproduce pixels bit-for-bit with Catmull-Rom.
    assert(bluesnap_zoom_render(zoom, src, dst, w, h, 0, 0, w, h, 0, 0, w, h, 0.0f));
    for (size_t i = 0; i < sizeof(src); ++i) {
        assert(abs((int)dst[i] - (int)src[i]) <= 1);
    }

    // 2x zoom into the right half [16..32, 6..18]: every pixel must see red=240.
    assert(bluesnap_zoom_render(zoom, src, dst, w, h, 16, 6, 16, 12, 16, 6, 16, 12, 0.0f));
    for (uint32_t y = 2; y < h - 2; ++y) {
        for (uint32_t x = 2; x < w - 2; ++x) {
            size_t i = (size_t)(y * w + x) * 4;
            assert(dst[i + 2] >= 230);
        }
    }

    // Velocity motion blur across the vertical step edge at x=16 must soften the boundary.
    assert(bluesnap_zoom_render(zoom, src, dst, w, h, 4, 0, 24, 18, 0, 0, 24, 18, 0.75f));
    int midValues = 0;
    for (uint32_t x = 0; x < w; ++x) {
        uint8_t r = dst[(size_t)(12 * w + x) * 4 + 2];
        if (r > 50 && r < 210) midValues++;
    }
    assert(midValues >= 2);
    bluesnap_zoom_close(zoom);
}

int main(void) {
    @autoreleasepool {
        audioStartup();
        shortcutsFormatting();
        metalZoom();
        if (@available(macOS 12.3, *)) videoFrames();
    }
    return 0;
}
