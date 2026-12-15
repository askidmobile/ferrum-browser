cbuffer QuadParams : register(b0) {
    float4 rect_ndc;
    float4 uv_bounds;
};

struct VsOut {
    float4 pos : SV_Position;
    float2 uv  : TEXCOORD0;
};

VsOut vs_main(uint vid : SV_VertexID) {
    float2 corner = float2((vid & 1u) ? 1.0 : 0.0, (vid >> 1u) ? 1.0 : 0.0);
    VsOut o;
    o.pos = float4(
        lerp(rect_ndc.x, rect_ndc.z, corner.x),
        lerp(rect_ndc.y, rect_ndc.w, corner.y),
        0.0,
        1.0
    );
    o.uv = float2(
        lerp(uv_bounds.x, uv_bounds.z, corner.x),
        lerp(uv_bounds.y, uv_bounds.w, corner.y)
    );
    return o;
}

Texture2D<float4> tex_ui : register(t0);
SamplerState      samp_ui : register(s0);

float4 ps_ui(VsOut inp) : SV_Target {
    return tex_ui.Sample(samp_ui, inp.uv);
}

Texture2D<float>  tex_y  : register(t0);
Texture2D<float2> tex_uv : register(t1);
SamplerState      samp_v : register(s0);

cbuffer YuvParams : register(b0) {
    float4 y_params; // (y_scale, y_bias, uv_scale_u, uv_scale_v)
    float4 coeffs;   // (rv, gu, gv, bu)
};

float4 ps_nv12(VsOut inp) : SV_Target {
    float y_raw = tex_y.Sample(samp_v, inp.uv);
    float2 uv_raw = tex_uv.Sample(samp_v, inp.uv * y_params.zw);
    float y = (y_raw + y_params.y) * y_params.x;
    float u = uv_raw.x - (128.0 / 255.0);
    float v = uv_raw.y - (128.0 / 255.0);
    float r = saturate(y + coeffs.x * v);
    float g = saturate(y + coeffs.y * u + coeffs.z * v);
    float b = saturate(y + coeffs.w * u);
    return float4(r, g, b, 1.0);
}
