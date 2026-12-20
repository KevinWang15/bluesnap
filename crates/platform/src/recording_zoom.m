// Metal GPU bicubic (Catmull-Rom) + analytical velocity motion-blur resampler
// for smooth screen-recording click zooms on macOS. Compiles its shader at
// runtime so building does not depend on the offline `metal` CLI tool.
#import <Foundation/Foundation.h>
#import <Metal/Metal.h>

typedef struct {
    uint32_t width;
    uint32_t height;
    float currLeft;
    float currTop;
    float currWidth;
    float currHeight;
    float prevLeft;
    float prevTop;
    float prevWidth;
    float prevHeight;
    float shutter;
    float _pad;
} BlueSnapZoomUniforms;

static NSString *const kZoomShaderSource = @""
    "#include <metal_stdlib>\n"
    "using namespace metal;\n"
    "\n"
    "struct ZoomUniforms {\n"
    "    uint width;\n"
    "    uint height;\n"
    "    float currLeft;\n"
    "    float currTop;\n"
    "    float currWidth;\n"
    "    float currHeight;\n"
    "    float prevLeft;\n"
    "    float prevTop;\n"
    "    float prevWidth;\n"
    "    float prevHeight;\n"
    "    float shutter;\n"
    "    float _pad;\n"
    "};\n"
    "\n"
    "inline float4 catmullWeights(float f) {\n"
    "    float f2 = f * f;\n"
    "    float f3 = f2 * f;\n"
    "    return float4(\n"
    "        -0.5f * f + f2 - 0.5f * f3,\n"
    "         1.0f - 2.5f * f2 + 1.5f * f3,\n"
    "         0.5f * f + 2.0f * f2 - 1.5f * f3,\n"
    "        -0.5f * f2 + 0.5f * f3\n"
    "    );\n"
    "}\n"
    "\n"
    "inline float3 sampleCatmullRom(texture2d<float, access::read> tex, float2 pos, int2 maxCoord) {\n"
    "    float2 p = pos - 0.5f;\n"
    "    float2 base = floor(p);\n"
    "    float2 frac = p - base;\n"
    "    int2 i0 = int2(base);\n"
    "    float4 wx = catmullWeights(frac.x);\n"
    "    float4 wy = catmullWeights(frac.y);\n"
    "    int xs[4] = {\n"
    "        clamp(i0.x - 1, 0, maxCoord.x),\n"
    "        clamp(i0.x,     0, maxCoord.x),\n"
    "        clamp(i0.x + 1, 0, maxCoord.x),\n"
    "        clamp(i0.x + 2, 0, maxCoord.x)\n"
    "    };\n"
    "    float3 sum = float3(0.0f);\n"
    "    for (int row = 0; row < 4; ++row) {\n"
    "        int y = clamp(i0.y + row - 1, 0, maxCoord.y);\n"
    "        float3 rowSum =\n"
    "            tex.read(uint2(xs[0], y)).rgb * wx[0] +\n"
    "            tex.read(uint2(xs[1], y)).rgb * wx[1] +\n"
    "            tex.read(uint2(xs[2], y)).rgb * wx[2] +\n"
    "            tex.read(uint2(xs[3], y)).rgb * wx[3];\n"
    "        sum += rowSum * wy[row];\n"
    "    }\n"
    "    return saturate(sum);\n"
    "}\n"
    "\n"
    "inline float3 sampleBilinear(texture2d<float, access::read> tex, float2 pos, int2 maxCoord) {\n"
    "    float2 p = pos - 0.5f;\n"
    "    float2 base = floor(p);\n"
    "    float2 frac = p - base;\n"
    "    int2 i0 = int2(base);\n"
    "    int x0 = clamp(i0.x,     0, maxCoord.x);\n"
    "    int x1 = clamp(i0.x + 1, 0, maxCoord.x);\n"
    "    int y0 = clamp(i0.y,     0, maxCoord.y);\n"
    "    int y1 = clamp(i0.y + 1, 0, maxCoord.y);\n"
    "    float3 c00 = tex.read(uint2(x0, y0)).rgb;\n"
    "    float3 c10 = tex.read(uint2(x1, y0)).rgb;\n"
    "    float3 c01 = tex.read(uint2(x0, y1)).rgb;\n"
    "    float3 c11 = tex.read(uint2(x1, y1)).rgb;\n"
    "    return mix(mix(c00, c10, frac.x), mix(c01, c11, frac.x), frac.y);\n"
    "}\n"
    "\n"
    "kernel void bluesnapZoom(\n"
    "    texture2d<float, access::read> src [[texture(0)]],\n"
    "    texture2d<float, access::write> dst [[texture(1)]],\n"
    "    constant ZoomUniforms &u [[buffer(0)]],\n"
    "    uint2 gid [[thread_position_in_grid]]\n"
    ") {\n"
    "    if (gid.x >= u.width || gid.y >= u.height) return;\n"
    "    int2 maxCoord = int2(int(u.width) - 1, int(u.height) - 1);\n"
    "    float2 uv = (float2(gid) + 0.5f) / float2(float(u.width), float(u.height));\n"
    "    float2 pCurr = float2(u.currLeft, u.currTop) + uv * float2(u.currWidth, u.currHeight);\n"
    "    float2 pPrev = float2(u.prevLeft, u.prevTop) + uv * float2(u.prevWidth, u.prevHeight);\n"
    "    float2 delta = (pCurr - pPrev) * u.shutter;\n"
    "    float blurLen = length(delta);\n"
    "    float3 rgb;\n"
    "    if (blurLen < 0.65f) {\n"
    "        rgb = sampleCatmullRom(src, pCurr, maxCoord);\n"
    "    } else {\n"
    "        if (blurLen > 28.0f) {\n"
    "            delta *= (28.0f / blurLen);\n"
    "            blurLen = 28.0f;\n"
    "        }\n"
    "        int samples = clamp(int(ceil(blurLen * 1.1f)) | 1, 3, 9);\n"
    "        float3 acc = float3(0.0f);\n"
    "        float invSpan = 1.0f / float(samples - 1);\n"
    "        for (int k = 0; k < samples; ++k) {\n"
    "            float t = float(k) * invSpan - 0.5f;\n"
    "            float2 pos = pCurr + delta * t;\n"
    "            acc += (samples <= 5) ? sampleCatmullRom(src, pos, maxCoord) : sampleBilinear(src, pos, maxCoord);\n"
    "        }\n"
    "        rgb = saturate(acc / float(samples));\n"
    "    }\n"
    "    dst.write(float4(rgb, 1.0f), gid);\n"
    "}\n";

@interface BlueSnapZoom : NSObject
@property(nonatomic, strong) id<MTLCommandQueue> queue;
@property(nonatomic, strong) id<MTLComputePipelineState> pipeline;
@property(nonatomic, strong) id<MTLTexture> srcTex;
@property(nonatomic, strong) id<MTLTexture> dstTex;
@property(nonatomic) uint32_t width;
@property(nonatomic) uint32_t height;
@end

@implementation BlueSnapZoom
- (BOOL)setupWidth:(uint32_t)width height:(uint32_t)height {
    if (width == 0 || height == 0) return NO;
    id<MTLDevice> device = MTLCreateSystemDefaultDevice();
    if (!device) return NO;
    id<MTLCommandQueue> queue = [device newCommandQueue];
    if (!queue) return NO;

    NSError *error = nil;
    id<MTLLibrary> library = [device newLibraryWithSource:kZoomShaderSource options:nil error:&error];
    if (!library) return NO;
    id<MTLFunction> fn = [library newFunctionWithName:@"bluesnapZoom"];
    if (!fn) return NO;
    id<MTLComputePipelineState> pipeline = [device newComputePipelineStateWithFunction:fn error:&error];
    if (!pipeline) return NO;

    MTLTextureDescriptor *srcDesc = [MTLTextureDescriptor texture2DDescriptorWithPixelFormat:MTLPixelFormatBGRA8Unorm
                                                                                       width:width
                                                                                      height:height
                                                                                   mipmapped:NO];
    srcDesc.storageMode = MTLStorageModeShared;
    srcDesc.usage = MTLTextureUsageShaderRead;
    id<MTLTexture> srcTex = [device newTextureWithDescriptor:srcDesc];

    MTLTextureDescriptor *dstDesc = [MTLTextureDescriptor texture2DDescriptorWithPixelFormat:MTLPixelFormatBGRA8Unorm
                                                                                       width:width
                                                                                      height:height
                                                                                   mipmapped:NO];
    dstDesc.storageMode = MTLStorageModeShared;
    dstDesc.usage = MTLTextureUsageShaderWrite;
    id<MTLTexture> dstTex = [device newTextureWithDescriptor:dstDesc];
    if (!srcTex || !dstTex) return NO;

    self.queue = queue;
    self.pipeline = pipeline;
    self.srcTex = srcTex;
    self.dstTex = dstTex;
    self.width = width;
    self.height = height;
    return YES;
}

- (BOOL)renderSrc:(const uint8_t *)src dst:(uint8_t *)dst uniforms:(BlueSnapZoomUniforms)u {
    if (!src || !dst || u.width != self.width || u.height != self.height) return NO;
    NSUInteger rowBytes = (NSUInteger)self.width * 4;
    MTLRegion region = MTLRegionMake2D(0, 0, self.width, self.height);
    [self.srcTex replaceRegion:region mipmapLevel:0 withBytes:src bytesPerRow:rowBytes];

    id<MTLCommandBuffer> cmd = [self.queue commandBuffer];
    if (!cmd) return NO;
    id<MTLComputeCommandEncoder> enc = [cmd computeCommandEncoder];
    if (!enc) return NO;
    [enc setComputePipelineState:self.pipeline];
    [enc setTexture:self.srcTex atIndex:0];
    [enc setTexture:self.dstTex atIndex:1];
    [enc setBytes:&u length:sizeof(u) atIndex:0];

    const NSUInteger tgW = 16;
    const NSUInteger tgH = 16;
    MTLSize threadsPerGroup = MTLSizeMake(tgW, tgH, 1);
    MTLSize groups = MTLSizeMake((self.width + tgW - 1) / tgW, (self.height + tgH - 1) / tgH, 1);
    [enc dispatchThreadgroups:groups threadsPerThreadgroup:threadsPerGroup];
    [enc endEncoding];

    [cmd commit];
    [cmd waitUntilCompleted];
    if (cmd.status != MTLCommandBufferStatusCompleted) return NO;

    [self.dstTex getBytes:dst bytesPerRow:rowBytes fromRegion:region mipmapLevel:0];
    return YES;
}
@end

void *bluesnap_zoom_open(uint32_t width, uint32_t height) {
    @autoreleasepool {
        BlueSnapZoom *zoom = [BlueSnapZoom new];
        if ([zoom setupWidth:width height:height]) {
            return (__bridge_retained void *)zoom;
        }
        return NULL;
    }
}

bool bluesnap_zoom_render(void *handle, const uint8_t *src, uint8_t *dst,
                          uint32_t width, uint32_t height,
                          float currLeft, float currTop, float currWidth, float currHeight,
                          float prevLeft, float prevTop, float prevWidth, float prevHeight,
                          float shutter) {
    if (!handle) return false;
    @autoreleasepool {
        BlueSnapZoom *zoom = (__bridge BlueSnapZoom *)handle;
        BlueSnapZoomUniforms u = {
            .width = width,
            .height = height,
            .currLeft = currLeft,
            .currTop = currTop,
            .currWidth = currWidth,
            .currHeight = currHeight,
            .prevLeft = prevLeft,
            .prevTop = prevTop,
            .prevWidth = prevWidth,
            .prevHeight = prevHeight,
            .shutter = shutter,
            ._pad = 0.0f,
        };
        return [zoom renderSrc:src dst:dst uniforms:u];
    }
}

void bluesnap_zoom_close(void *handle) {
    if (!handle) return;
    @autoreleasepool {
        BlueSnapZoom *zoom = (__bridge_transfer BlueSnapZoom *)handle;
        (void)zoom;
    }
}
