// The audio services deliver planar float samples on their own queues.
// Keep a bounded stereo PCM buffer for Rust to drain on the capture thread.
#import <AVFoundation/AVFoundation.h>
#import <ScreenCaptureKit/ScreenCaptureKit.h>

@interface BlueSnapAudio : NSObject <SCStreamOutput, SCStreamDelegate>
@property(nonatomic, strong) AVAudioEngine *engine;
@property(nonatomic, strong) SCStream *stream API_AVAILABLE(macos(13.0));
@property(nonatomic, strong) NSMutableData *pcm;
@property(nonatomic) BOOL recording;
@property(nonatomic) NSUInteger capacity;
@property(nonatomic) BOOL failed;
@end

@implementation BlueSnapAudio
- (void)append:(AVAudioPCMBuffer *)buffer {
    @synchronized(self) {
        // Other devices can still be asking for permission or starting up.
        // Pre-roll has no place on the recording timeline.
        if (!self.recording || self.failed) return;
        AVAudioFrameCount count = buffer.frameLength;
        float *const *planes = buffer.floatChannelData;
        if (!planes || !buffer.format.channelCount || self.pcm.length + (NSUInteger)count * 4 > self.capacity) {
            self.failed = YES;
            return;
        }
        NSUInteger offset = self.pcm.length;
        [self.pcm increaseLengthBy:count * 4];
        int16_t *dst = (int16_t *)((uint8_t *)self.pcm.mutableBytes + offset);
        const float *left = planes[0], *right = planes[buffer.format.channelCount > 1 ? 1 : 0];
        NSUInteger stride = buffer.stride;
        for (AVAudioFrameCount i = 0; i < count; ++i) {
            *dst++ = (int16_t)(fmaxf(-1, fminf(left[i * stride], 1)) * 32767);
            *dst++ = (int16_t)(fmaxf(-1, fminf(right[i * stride], 1)) * 32767);
        }
    }
}

- (void)stream:(SCStream *)stream didOutputSampleBuffer:(CMSampleBufferRef)sample
        ofType:(SCStreamOutputType)type API_AVAILABLE(macos(13.0)) {
    if (type != SCStreamOutputTypeAudio || !CMSampleBufferDataIsReady(sample)) return;
    AVAudioFormat *format = [[AVAudioFormat alloc]
        initWithCMAudioFormatDescription:CMSampleBufferGetFormatDescription(sample)];
    AVAudioFrameCount count = (AVAudioFrameCount)CMSampleBufferGetNumSamples(sample);
    AVAudioPCMBuffer *buffer = [[AVAudioPCMBuffer alloc] initWithPCMFormat:format frameCapacity:count];
    buffer.frameLength = count;
    if (buffer && !CMSampleBufferCopyPCMDataIntoAudioBufferList(sample, 0, count, buffer.mutableAudioBufferList)) {
        [self append:buffer];
    } else {
        @synchronized(self) { self.failed = YES; }
    }
}

- (void)stream:(SCStream *)stream didStopWithError:(NSError *)error API_AVAILABLE(macos(13.0)) {
    @synchronized(self) { self.failed = YES; }
}

- (BOOL)startSystem API_AVAILABLE(macos(13.0)) {
    // Resolve ScreenCaptureKit lazily so screenshots still work on macOS 11.
    NSBundle *kit = [NSBundle bundleWithPath:@"/System/Library/Frameworks/ScreenCaptureKit.framework"];
    Class shareable = [kit classNamed:@"SCShareableContent"];
    if (!shareable) return NO;
    dispatch_semaphore_t ready = dispatch_semaphore_create(0);
    __block SCDisplay *display;
    [shareable getShareableContentExcludingDesktopWindows:YES onScreenWindowsOnly:YES
        completionHandler:^(SCShareableContent *content, NSError * __unused error) {
            display = content.displays.firstObject;
            dispatch_semaphore_signal(ready);
        }];
    if (dispatch_semaphore_wait(ready, dispatch_time(DISPATCH_TIME_NOW, 10 * NSEC_PER_SEC)) || !display) return NO;
    SCContentFilter *filter = [[[kit classNamed:@"SCContentFilter"] alloc] initWithDisplay:display excludingWindows:@[]];
    SCStreamConfiguration *config = [[kit classNamed:@"SCStreamConfiguration"] new];
    config.width = config.height = 2;
    config.minimumFrameInterval = CMTimeMake(1, 1);
    config.capturesAudio = YES;
    config.sampleRate = 48000;
    config.channelCount = 2;
    self.stream = [[[kit classNamed:@"SCStream"] alloc] initWithFilter:filter configuration:config delegate:self];
    dispatch_queue_t queue = dispatch_queue_create("bluesnap.audio", DISPATCH_QUEUE_SERIAL);
    if (![self.stream addStreamOutput:self type:SCStreamOutputTypeAudio sampleHandlerQueue:queue error:NULL]) return NO;
    __block BOOL ok = NO;
    [self.stream startCaptureWithCompletionHandler:^(NSError *error) {
        ok = error == nil;
        dispatch_semaphore_signal(ready);
    }];
    if (dispatch_semaphore_wait(ready, dispatch_time(DISPATCH_TIME_NOW, 10 * NSEC_PER_SEC))) return NO;
    return ok;
}

- (BOOL)startMic:(uint32_t *)rate {
    // Run off the UI thread so the OS can present the permission prompt.
    dispatch_semaphore_t ready = dispatch_semaphore_create(0);
    __block BOOL allowed = NO;
    [AVCaptureDevice requestAccessForMediaType:AVMediaTypeAudio completionHandler:^(BOOL granted) {
        allowed = granted;
        dispatch_semaphore_signal(ready);
    }];
    if (dispatch_semaphore_wait(ready, dispatch_time(DISPATCH_TIME_NOW, 60 * NSEC_PER_SEC)) || !allowed) return NO;
    self.engine = [AVAudioEngine new];
    AVAudioInputNode *input = self.engine.inputNode;
    AVAudioFormat *format = [input outputFormatForBus:0];
    if (!format.channelCount || !format.sampleRate) return NO;
    *rate = (uint32_t)format.sampleRate;
    __weak BlueSnapAudio *weak = self;
    [input installTapOnBus:0 bufferSize:1024 format:nil block:^(AVAudioPCMBuffer *buffer, AVAudioTime * __unused time) {
        [weak append:buffer];
    }];
    return [self.engine startAndReturnError:NULL];
}

- (void)stop {
    @synchronized(self) { self.recording = NO; }
    [self.engine stop];
    if (@available(macOS 13.0, *)) {
        [self.stream stopCaptureWithCompletionHandler:nil];
        self.stream = nil;
    }
}
@end

void *bluesnap_audio_open(bool system, uint32_t *rate) {
    @autoreleasepool {
        BlueSnapAudio *audio = [BlueSnapAudio new];
        BOOL started = NO;
        if (system) {
            *rate = 48000;
            if (@available(macOS 13.0, *)) {
                started = [audio startSystem];
            }
        } else {
            started = [audio startMic:rate];
        }
        if (started) {
            // Four seconds of stereo i16 at the actual device rate.
            audio.capacity = (NSUInteger)*rate * 4 * 2 * sizeof(int16_t);
            audio.pcm = [NSMutableData dataWithCapacity:audio.capacity];
            return (__bridge_retained void *)audio;
        }
        [audio stop];
        return NULL;
    }
}

int bluesnap_audio_read(void *handle, int16_t *dst, size_t capacity) {
    BlueSnapAudio *audio = (__bridge BlueSnapAudio *)handle;
    @synchronized(audio) {
        NSUInteger bytes = audio.pcm.length;
        if (audio.failed || bytes > capacity * sizeof(*dst)) return -1;
        // The engine primes every device once just before starting its clock.
        audio.recording = YES;
        if (bytes) memcpy(dst, audio.pcm.bytes, bytes);
        audio.pcm.length = 0;
        return (int)(bytes / sizeof(*dst));
    }
}

void bluesnap_audio_close(void *handle) {
    @autoreleasepool {
        BlueSnapAudio *audio = (__bridge_transfer BlueSnapAudio *)handle;
        [audio stop];
    }
}
