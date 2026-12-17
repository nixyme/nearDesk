Texture2D<float4> previous : register(t0);
Texture2D<float4> current : register(t1);
StructuredBuffer<uint> candidates : register(t2);
RWStructuredBuffer<uint> changed : register(u0);
groupshared uint different;

[numthreads(16, 16, 1)]
void main(uint3 group : SV_GroupID, uint3 thread : SV_GroupThreadID, uint index : SV_GroupIndex) {
    uint width, height;
    current.GetDimensions(width, height);
    uint columns = (width + 127) / 128;
    uint tile = candidates[group.x];
    uint2 origin = uint2(tile % columns, tile / columns) * 128;
    if (index == 0) different = 0;
    GroupMemoryBarrierWithGroupSync();
    bool mismatch = false;
    for (uint y = thread.y; y < 128 && origin.y + y < height && !mismatch; y += 16) {
        for (uint x = thread.x; x < 128 && origin.x + x < width; x += 16) {
            int3 p = int3(origin + uint2(x, y), 0);
            if (any(current.Load(p) != previous.Load(p))) { mismatch = true; break; }
        }
    }
    if (mismatch) InterlockedOr(different, 1);
    GroupMemoryBarrierWithGroupSync();
    if (index == 0) changed[group.x] = different;
}
