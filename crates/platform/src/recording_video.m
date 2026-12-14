// Live Mac inputs. Only the capture worker waits for device initialization.
// The delegate retains one immutable pixel buffer, never a queue of frames.
#import <AVFoundation/AVFoundation.h>
#import <Accelerate/Accelerate.h>
#import <ScreenCaptureKit/ScreenCaptureKit.h>
#import <dlfcn.h>

@interface BlueSnapVideo : NSObject <SCStreamOutput, SCStreamDelegate, AVCaptureVideoDataOutputSampleBufferDelegate>
@property(nonatomic, strong) SCStream *stream API_AVAILABLE(macos(12.3));
@property(nonatomic, strong) AVCaptureSession *camera;
@property(nonatomic, strong) NSMutableData *scaled;
@property(nonatomic, strong) NSCondition *ready;
@property(nonatomic, strong) NSString *statusKey;
@property(nonatomic, strong) id latest;
@property(nonatomic) BOOL ended;
@property(nonatomic) BOOL changed;
@property(nonatomic) uint64_t lastFrame;
@end

@implementation BlueSnapVideo
- (instancetype)init {
    if ((self = [super init])) _ready = [NSCondition new];
    return self;
}

- (void)finish {
    [self.ready lock];
    self.ended = YES;
    self.latest = nil;
    [self.ready signal];
    [self.ready unlock];
}

- (void)stop {
    [self finish];
    if (@available(macOS 12.3, *)) {
        [self.stream stopCaptureWithCompletionHandler:nil];
        self.stream = nil;
    }
    [self.camera stopRunning];
    self.camera = nil;
}

- (void)accept:(CMSampleBufferRef)sample {
    CVPixelBufferRef pixel = CMSampleBufferGetImageBuffer(sample);
    if (!pixel || CVPixelBufferGetPixelFormatType(pixel) != kCVPixelFormatType_32BGRA) return;
    [self.ready lock];
    if (!self.ended) {
        self.latest = (__bridge id)pixel;
        self.changed = YES;
        self.lastFrame = clock_gettime_nsec_np(CLOCK_UPTIME_RAW);
        [self.ready signal];
    }
    [self.ready unlock];
}

- (BOOL)awaitFirstFrame {
    NSDate *until = [NSDate dateWithTimeIntervalSinceNow:8];
    [self.ready lock];
    while (!self.latest && !self.ended && [self.ready waitUntilDate:until]) {}
    BOOL ok = self.latest != nil && !self.ended;
    [self.ready unlock];
    return ok;
}

- (void)stream:(SCStream *)stream didStopWithError:(NSError *)error API_AVAILABLE(macos(12.3)) {
    [self finish];
}

- (void)stream:(SCStream *)stream didOutputSampleBuffer:(CMSampleBufferRef)sample
        ofType:(SCStreamOutputType)type API_AVAILABLE(macos(12.3)) {
    if (type == SCStreamOutputTypeScreen) [self acceptScreen:sample];
}

- (void)acceptScreen:(CMSampleBufferRef)sample API_AVAILABLE(macos(12.3)) {
    if (!CMSampleBufferDataIsReady(sample)) return;
    NSArray *attachments = (__bridge NSArray *)CMSampleBufferGetSampleAttachmentsArray(sample, false);
    NSNumber *status = [attachments.firstObject objectForKey:self.statusKey];
    if (!status) return;
    switch (status.integerValue) {
        case SCFrameStatusComplete:
        case SCFrameStatusStarted:
            [self accept:sample];
            break;
        case SCFrameStatusIdle:
            // A static display still has a valid last frame.
            break;
        default:
            // Never keep recording a stale image after revocation or display sleep.
            [self finish];
    }
}

- (void)captureOutput:(AVCaptureOutput *)output didOutputSampleBuffer:(CMSampleBufferRef)sample
       fromConnection:(AVCaptureConnection *)connection {
    if (CMSampleBufferDataIsReady(sample)) [self accept:sample];
}

- (BOOL)startCamera {
    AVCaptureDevice *device = [AVCaptureDevice defaultDeviceWithMediaType:AVMediaTypeVideo];
    if (!device) return NO;
    AVCaptureDeviceInput *input = [AVCaptureDeviceInput deviceInputWithDevice:device error:nil];
    AVCaptureSession *session = [AVCaptureSession new];
    if (!input || ![session canAddInput:input]) return NO;
    [session addInput:input];
    // Let the device negotiate the frame rate. A small camera overlay does
    // not require an additional full-resolution video stream.
    if ([session canSetSessionPreset:AVCaptureSessionPreset640x480]) {
        session.sessionPreset = AVCaptureSessionPreset640x480;
    } else if ([session canSetSessionPreset:AVCaptureSessionPresetMedium]) {
        session.sessionPreset = AVCaptureSessionPresetMedium;
    }
    AVCaptureVideoDataOutput *output = [AVCaptureVideoDataOutput new];
    output.videoSettings = @{(NSString *)kCVPixelBufferPixelFormatTypeKey: @(kCVPixelFormatType_32BGRA)};
    output.alwaysDiscardsLateVideoFrames = YES;
    [output setSampleBufferDelegate:self queue:dispatch_queue_create("bluesnap.camera", DISPATCH_QUEUE_SERIAL)];
    if (![session canAddOutput:output]) return NO;
    [session addOutput:output];
    // The overlay always mirrors in copyPixels. Some front-facing devices
    // enable automatic mirroring when the capture session is configured.
    AVCaptureConnection *connection = [output connectionWithMediaType:AVMediaTypeVideo];
    if (connection.isVideoMirroringSupported) {
        connection.automaticallyAdjustsVideoMirroring = NO;
        connection.videoMirrored = NO;
    }
    self.camera = session;
    [session startRunning];
    return session.isRunning && [self awaitFirstFrame];
}
@end

// Resolve the status key lazily, like the framework classes, to avoid
// introducing a hard runtime dependency on ScreenCaptureKit on macOS 11.
static NSString *frameStatusKey(void) {
    static NSString *key;
    static dispatch_once_t once;
    dispatch_once(&once, ^{
        void *kit = dlopen("/System/Library/Frameworks/ScreenCaptureKit.framework/ScreenCaptureKit", RTLD_LAZY);
        if (!kit) return;
        CFStringRef const *symbol = dlsym(kit, "SCStreamFrameInfoStatus");
        if (symbol) key = (__bridge NSString *)*symbol;
    });
    return key;
}

static BOOL startScreen(BlueSnapVideo *video, CGDirectDisplayID displayID, CGWindowID windowID,
                        CGRect source, uint32_t width, uint32_t height, uint32_t fps,
                        const uint32_t *exclude, size_t count) API_AVAILABLE(macos(12.3)) {
    video.statusKey = frameStatusKey();
    if (!video.statusKey) return NO;
    NSBundle *kit = [NSBundle bundleWithPath:@"/System/Library/Frameworks/ScreenCaptureKit.framework"];
    Class shareable = [kit classNamed:@"SCShareableContent"];
    if (!shareable) return NO;
    __block SCShareableContent *content;
    dispatch_semaphore_t ready = dispatch_semaphore_create(0);
    [shareable getShareableContentExcludingDesktopWindows:NO onScreenWindowsOnly:YES
        completionHandler:^(SCShareableContent *value, NSError * __unused error) {
            content = value;
            dispatch_semaphore_signal(ready);
        }];
    if (dispatch_semaphore_wait(ready, dispatch_time(DISPATCH_TIME_NOW, 10 * NSEC_PER_SEC)) || !content) return NO;

    SCStreamConfiguration *config = [[kit classNamed:@"SCStreamConfiguration"] new];
    config.width = width;
    config.height = height;
    config.pixelFormat = kCVPixelFormatType_32BGRA;
    config.colorSpaceName = kCGColorSpaceSRGB;
    config.minimumFrameInterval = CMTimeMake(1, fps);
    config.showsCursor = NO; // Render the pointer once in the shared compositor.
    config.queueDepth = 3;
    if (@available(macOS 14.0, *)) config.captureResolution = SCCaptureResolutionBest;
    Class filters = [kit classNamed:@"SCContentFilter"];
    SCContentFilter *filter = nil;
    if (windowID) {
        config.scalesToFit = YES;
        for (SCWindow *window in content.windows) {
            if (window.windowID == windowID) {
                filter = [[filters alloc] initWithDesktopIndependentWindow:window];
                break;
            }
        }
        if (@available(macOS 14.0, *)) {
            config.ignoreShadowsSingleWindow = YES;
            config.shouldBeOpaque = YES;
        }
    } else {
        NSMutableArray *hidden = [NSMutableArray array];
        for (SCWindow *window in content.windows) {
            for (size_t i = 0; i < count; i++) {
                if (window.windowID == exclude[i]) [hidden addObject:window];
            }
        }
        for (SCDisplay *display in content.displays) {
            if (display.displayID == displayID) {
                filter = [[filters alloc] initWithDisplay:display excludingWindows:hidden];
                break;
            }
        }
        // sourceRect is in display-local points. Stream dimensions are pixels.
        config.sourceRect = source;
    }
    if (!filter) return NO;

    video.stream = [[[kit classNamed:@"SCStream"] alloc] initWithFilter:filter configuration:config delegate:video];
    dispatch_queue_t queue = dispatch_queue_create("bluesnap.screen", DISPATCH_QUEUE_SERIAL);
    if (![video.stream addStreamOutput:video type:SCStreamOutputTypeScreen sampleHandlerQueue:queue error:nil]) return NO;
    __block BOOL started = NO;
    [video.stream startCaptureWithCompletionHandler:^(NSError *error) {
        started = error == nil;
        dispatch_semaphore_signal(ready);
    }];
    if (dispatch_semaphore_wait(ready, dispatch_time(DISPATCH_TIME_NOW, 10 * NSEC_PER_SEC))) return NO;
    return started && [video awaitFirstFrame];
}

// Availability is checked before opening the stream. A nil handle always
// means failure, including a permission denial or a vanished source.
void *bluesnap_screen_open(uint32_t display, uint32_t window, int32_t x, int32_t y, uint32_t width,
                           uint32_t height, double scale, uint32_t fps, const uint32_t *exclude,
                           size_t count) API_AVAILABLE(macos(12.3)) {
    @autoreleasepool {
        BlueSnapVideo *video = [BlueSnapVideo new];
        CGRect source = CGRectMake(x / scale, y / scale, width / scale, height / scale);
        if (startScreen(video, display, window, source, width, height, fps, exclude, count)) {
            return (__bridge_retained void *)video;
        }
        [video stop];
        return NULL;
    }
}

bool bluesnap_camera_access(void) {
    @autoreleasepool {
        dispatch_semaphore_t ready = dispatch_semaphore_create(0);
        __block BOOL allowed = NO;
        [AVCaptureDevice requestAccessForMediaType:AVMediaTypeVideo completionHandler:^(BOOL granted) {
            allowed = granted;
            dispatch_semaphore_signal(ready);
        }];
        return !dispatch_semaphore_wait(ready, dispatch_time(DISPATCH_TIME_NOW, 60 * NSEC_PER_SEC)) && allowed;
    }
}

void *bluesnap_camera_open(void) {
    @autoreleasepool {
        BlueSnapVideo *video = [BlueSnapVideo new];
        if ([video startCamera]) return (__bridge_retained void *)video;
        [video stop];
        return NULL;
    }
}

static BOOL copyPixels(CVPixelBufferRef pixel, uint8_t *dst, size_t w, size_t h, void *scaled) {
    size_t width = CVPixelBufferGetWidth(pixel), height = CVPixelBufferGetHeight(pixel);
    size_t stride = CVPixelBufferGetBytesPerRow(pixel);
    uint8_t *src = CVPixelBufferGetBaseAddress(pixel);
    if (!src || stride < width * 4) return NO;
    if (!scaled) {
        if (width != w || height != h) return NO;
        if (stride == w * 4) {
            memcpy(dst, src, w * h * 4);
        } else {
            for (size_t y = 0; y < h; ++y) memcpy(dst + y * w * 4, src + y * stride, w * 4);
        }
        return YES;
    }
    size_t edge = MIN(width, height);
    if (!edge || w != h) return NO;
    src += (height - edge) / 2 * stride + (width - edge) / 2 * 4;
    vImage_Buffer crop = {src, edge, edge, stride};
    vImage_Buffer square = {scaled, h, w, w * 4};
    vImage_Buffer mirrored = {dst, h, w, w * 4};
    if (vImageScale_ARGB8888(&crop, &square, NULL, kvImageNoFlags) != kvImageNoError) return NO;
    return vImageHorizontalReflect_ARGB8888(&square, &mirrored, kvImageNoFlags) == kvImageNoError;
}

bool bluesnap_video_read(void *handle, uint8_t *dst, uint32_t width, uint32_t height) {
    @autoreleasepool {
        BlueSnapVideo *video = (__bridge BlueSnapVideo *)handle;
        BOOL camera = video.camera != nil;
        [video.ready lock];
        id frame = video.latest;
        BOOL valid = frame && !video.ended &&
            (!camera || clock_gettime_nsec_np(CLOCK_UPTIME_RAW) - video.lastFrame < 3 * NSEC_PER_SEC);
        // The capture worker can take over at a different overlay size.
        size_t bytes = (size_t)width * height * 4;
        BOOL resized = camera && video.scaled.length != bytes;
        BOOL copy = valid && (!camera || video.changed || resized);
        video.changed = NO;
        [video.ready unlock];
        if (!copy) return valid;
        // vImage reflection requires a distinct destination. Resize only on
        // the capture thread, never on AVFoundation's sample delivery queue.
        if (resized) {
            video.scaled = [NSMutableData dataWithLength:bytes];
            if (!video.scaled) return false;
        }
        // Keep the frame alive through unlock, even if a newer sample arrives.
        CVPixelBufferRef pixel = (__bridge_retained CVPixelBufferRef)frame;
        BOOL ok = CVPixelBufferLockBaseAddress(pixel, kCVPixelBufferLock_ReadOnly) == kCVReturnSuccess;
        if (ok) {
            ok = copyPixels(pixel, dst, width, height, video.scaled.mutableBytes);
            CVPixelBufferUnlockBaseAddress(pixel, kCVPixelBufferLock_ReadOnly);
        }
        CVPixelBufferRelease(pixel);
        return ok;
    }
}

void bluesnap_video_close(void *handle) {
    @autoreleasepool {
        BlueSnapVideo *video = (__bridge_transfer BlueSnapVideo *)handle;
        [video stop];
    }
}
