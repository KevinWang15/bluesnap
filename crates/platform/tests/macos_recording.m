// Exercise the private delegates with synthetic buffers. No devices or
// Screen Recording permission are needed on the macOS CI runner.
#import "../src/recording_audio.m"
#import "../src/recording_video.m"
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

int main(void) {
    @autoreleasepool {
        audioStartup();
        if (@available(macOS 12.3, *)) videoFrames();
    }
    return 0;
}
