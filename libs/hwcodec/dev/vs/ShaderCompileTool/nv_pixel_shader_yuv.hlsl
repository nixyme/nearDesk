Texture2D<float> luma : register(t0);
Texture2D<float2> chroma : register(t1);
Texture2D<float> chromaV : register(t2);
SamplerState linearSampler : register(s0);

cbuffer Conversion : register(b0) {
    float yOffset, yScale, chromaScale, planar;
    float redV, greenU, greenV, blueU;
};

float4 PS(float4 position : SV_POSITION, float2 uv : TEXCOORD0) : SV_TARGET {
    int3 pixel = int3(position.xy, 0);
    float y = (luma.Load(pixel) - yOffset) * yScale;
    float2 cbcr;
    if (planar > 0.5)
        cbcr = float2(chroma.Load(pixel).r, chromaV.Load(pixel));
    else
        cbcr = chroma.Sample(linearSampler, uv);
    cbcr = (cbcr - 128.0 / 255.0) * chromaScale;
    return float4(y + redV * cbcr.y, y + dot(float2(greenU, greenV), cbcr),
                  y + blueU * cbcr.x, 1.0);
}
