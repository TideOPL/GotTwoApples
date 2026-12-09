// SPDX-License-Identifier: GPL-3.0-or-later
//! Self-contained DirectX 12 fullscreen alpha-blended RGBA overlay pass.
//!
//! Draws a `DXGI_FORMAT_B8G8R8A8_UNORM` or `R8G8B8A8_UNORM` overlay texture over
//! any host swapchain backbuffer already in `D3D12_RESOURCE_STATE_RENDER_TARGET` state
//! using a single root descriptor table + 3-vertex fullscreen triangle (`DrawInstanced(3, 1, 0, 0)`).

#[cfg(windows)]
use std::sync::Mutex;

#[cfg(windows)]
use windows::Win32::Graphics::Direct3D::{
    D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST, ID3DBlob,
};
#[cfg(windows)]
use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
#[cfg(windows)]
use windows::Win32::Graphics::Direct3D12::*;
#[cfg(windows)]
use windows::Win32::Graphics::Dxgi::Common::*;
#[cfg(windows)]
use windows::core::{PCSTR, s};

#[cfg(windows)]
const SHADER_SRC: &str = r#"
Texture2D<float4> gOverlay : register(t0);
SamplerState gSamp : register(s0);

struct VSOut {
    float4 pos : SV_Position;
    float2 uv  : TEXCOORD0;
};

VSOut VSMain(uint id : SV_VertexID) {
    VSOut o;
    float2 p = float2((id == 1) ? 3.0 : -1.0, (id == 2) ? -3.0 : 1.0);
    o.pos = float4(p, 0.0, 1.0);
    o.uv  = float2((p.x + 1.0) * 0.5, (1.0 - p.y) * 0.5);
    return o;
}

float4 PSMain(VSOut i) : SV_Target {
    return gOverlay.Sample(gSamp, i.uv);
}
"#;

#[cfg(windows)]
const QUAD_RING: u32 = 8;

#[cfg(windows)]
struct QuadPipeline {
    root_sig: ID3D12RootSignature,
    pso: ID3D12PipelineState,
    rtv_format: DXGI_FORMAT,
    srv_heap: ID3D12DescriptorHeap,
    rtv_heap: ID3D12DescriptorHeap,
    srv_step: u32,
    rtv_step: u32,
    next: u32,
    device_ptr: usize,
}

#[cfg(windows)]
unsafe impl Send for QuadPipeline {}

#[cfg(windows)]
static PIPELINE: Mutex<Vec<QuadPipeline>> = Mutex::new(Vec::new());

#[cfg(windows)]
static POSTFX_PIPELINE: Mutex<Vec<QuadPipeline>> = Mutex::new(Vec::new());

#[cfg(windows)]
struct ScratchCopy {
    tex: ID3D12Resource,
    width: u64,
    height: u32,
    format: DXGI_FORMAT,
    device_ptr: usize,
}

#[cfg(windows)]
unsafe impl Send for ScratchCopy {}

#[cfg(windows)]
static POSTFX_SCRATCH: Mutex<Vec<ScratchCopy>> = Mutex::new(Vec::new());

#[cfg(windows)]
const POSTFX_SHADER_SRC: &str = r#"
cbuffer PostFx : register(b0) {
    uint  mode;
    float strength;
    float exposure;
    float contrast;
    float saturation;
    float time_sec;
    float _pad0;
    float _pad1;
};
Texture2D<float4> gScene : register(t0);
SamplerState gSamp : register(s0);

struct VSOut {
    float4 pos : SV_Position;
    float2 uv  : TEXCOORD0;
};

VSOut VSMain(uint id : SV_VertexID) {
    VSOut o;
    float2 p = float2((id == 1) ? 3.0 : -1.0, (id == 2) ? -3.0 : 1.0);
    o.pos = float4(p, 0.0, 1.0);
    o.uv  = float2((p.x + 1.0) * 0.5, (1.0 - p.y) * 0.5);
    return o;
}

float hash12(float2 p, float t) {
    return frac(sin(dot(p, float2(12.9898, 78.233)) + t * 37.719) * 43758.5453);
}

float3 flir_ironbow(float l) {
    l = saturate(l);
    if (l < 0.25) return lerp(float3(0.04, 0.03, 0.22), float3(0.36, 0.04, 0.56), l / 0.25);
    if (l < 0.55) return lerp(float3(0.36, 0.04, 0.56), float3(0.88, 0.14, 0.20), (l - 0.25) / 0.30);
    if (l < 0.82) return lerp(float3(0.88, 0.14, 0.20), float3(1.00, 0.72, 0.08), (l - 0.55) / 0.27);
    return lerp(float3(1.00, 0.72, 0.08), float3(1.00, 0.99, 0.90), (l - 0.82) / 0.18);
}

float4 PSMain(VSOut i) : SV_Target {
    float2 uv = i.uv;
    float s = saturate(strength);
    float3 col;
    if (mode == 8u) {
        float amp = 0.014 * s;
        float2 d = float2(
            sin(uv.y * 11.0 + time_sec * 2.4) * amp + cos(uv.x * 5.0 - time_sec * 1.6) * (amp * 0.45),
            cos(uv.x * 9.0 + time_sec * 2.1) * amp
        );
        float ca = 0.005 * s;
        col.r = gScene.Sample(gSamp, saturate(uv + d + float2(ca, 0.0))).r;
        col.g = gScene.Sample(gSamp, saturate(uv + d)).g;
        col.b = gScene.Sample(gSamp, saturate(uv + d - float2(ca, 0.0))).b;
    } else {
        col = gScene.Sample(gSamp, uv).rgb;
    }

    col = saturate((col * exp2(exposure) - 0.5) * contrast + 0.5);
    float luma = saturate(dot(col, float3(0.2126, 0.7152, 0.0722)));
    col = saturate(lerp(luma.xxx, col, saturation));

    float2 p = (uv - 0.5) * 2.0;
    float r2 = dot(p, p);
    float3 graded = col;

    if (mode == 1u) {
        float boosted = saturate(pow(max(luma, 1e-4), 0.62) * 1.48);
        float scan = (fmod(floor(i.pos.y), 4.0) < 1.0) ? 0.86 : 1.0;
        float grain = (hash12(i.pos.xy, time_sec) - 0.5) * 0.11;
        float vig = clamp(1.0 - smoothstep(0.65, 1.65, r2) * 0.72, 0.22, 1.0);
        float g = saturate((boosted + grain) * scan * vig);
        graded = float3(g * 0.12, min(g * 1.05, 1.0), g * 0.26);
    } else if (mode == 2u) {
        float heat = smoothstep(0.04, 0.92, luma * 1.12);
        graded = flir_ironbow(heat);
        if (fmod(floor(i.pos.y), 6.0) < 1.0) graded *= 0.93;
    } else if (mode == 3u) {
        float hi = smoothstep(0.32, 0.86, luma);
        float3 sh = col * float3(0.72, 1.12, 1.28) + float3(0.04, 0.08, 0.14);
        float3 hl = col * float3(1.26, 0.76, 1.16) + float3(0.14, 0.02, 0.10);
        float vig = 1.0 - smoothstep(0.75, 1.85, r2) * 0.28;
        graded = lerp(sh, hl, hi) * vig;
    } else if (mode == 4u) {
        float hi = smoothstep(0.25, 0.85, luma);
        float3 sh = col * float3(0.88, 1.02, 1.10) + float3(0.00, 0.03, 0.04);
        float3 hl = col * float3(1.24, 1.05, 0.74) + float3(0.10, 0.04, 0.00);
        graded = lerp(sh, hl, hi);
    } else if (mode == 5u) {
        float bw = smoothstep(0.08, 0.90, luma);
        float vig = 1.0 - smoothstep(0.50, 1.65, r2) * 0.58;
        graded = float3(0.94, 0.98, 1.06) * (bw * vig);
    } else if (mode == 6u) {
        float hi = smoothstep(0.58, 0.96, luma);
        float3 base_c = col * float3(1.18, 0.62, 1.32) + float3(0.10, 0.00, 0.14);
        float3 spec_c = col * float3(0.65, 1.22, 1.30) + float3(0.00, 0.12, 0.14);
        graded = lerp(base_c, spec_c, hi);
    } else if (mode == 7u) {
        float vig = 1.0 - smoothstep(0.35, 1.50, r2) * 0.55;
        graded = col * float3(0.22, 0.26, 0.36) * vig;
    } else if (mode == 8u) {
        float vig = 1.0 - smoothstep(0.65, 1.75, r2) * 0.35;
        graded = col * float3(1.08, 1.01, 0.92) * vig;
    }

    float3 out_c = (mode == 0u || mode == 8u) ? graded : lerp(col, graded, s);
    return float4(saturate(out_c), 1.0);
}
"#;

#[cfg(windows)]
fn compile_hlsl_src(src: &str, entry: PCSTR, target: PCSTR) -> Option<ID3DBlob> {
    let mut blob: Option<ID3DBlob> = None;
    let mut err: Option<ID3DBlob> = None;
    unsafe {
        if D3DCompile(
            src.as_ptr().cast(),
            src.len(),
            None,
            None,
            None,
            entry,
            target,
            0,
            0,
            &mut blob,
            Some(&mut err),
        )
        .is_ok()
        {
            blob
        } else {
            let msg = err
                .as_ref()
                .map(|b| {
                    let bytes = std::slice::from_raw_parts(
                        b.GetBufferPointer().cast::<u8>(),
                        b.GetBufferSize(),
                    );
                    String::from_utf8_lossy(bytes).into_owned()
                })
                .unwrap_or_else(|| "unknown D3DCompile error".into());
            tracing::warn!(error = %msg, "GotTwoApples d3d12_quad HLSL compile failed");
            None
        }
    }
}

#[cfg(windows)]
fn compile_hlsl(entry: PCSTR, target: PCSTR) -> Option<ID3DBlob> {
    compile_hlsl_src(SHADER_SRC, entry, target)
}

#[cfg(windows)]
fn create_pipeline(device: &ID3D12Device, format: DXGI_FORMAT) -> Option<QuadPipeline> {
    let vs = compile_hlsl(s!("VSMain"), s!("vs_5_0"))?;
    let ps = compile_hlsl(s!("PSMain"), s!("ps_5_0"))?;

    let range = D3D12_DESCRIPTOR_RANGE {
        RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_SRV,
        NumDescriptors: 1,
        BaseShaderRegister: 0,
        RegisterSpace: 0,
        OffsetInDescriptorsFromTableStart: 0,
    };
    let param = D3D12_ROOT_PARAMETER {
        ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
        Anonymous: D3D12_ROOT_PARAMETER_0 {
            DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE {
                NumDescriptorRanges: 1,
                pDescriptorRanges: &range,
            },
        },
        ShaderVisibility: D3D12_SHADER_VISIBILITY_PIXEL,
    };
    let sampler = D3D12_STATIC_SAMPLER_DESC {
        Filter: D3D12_FILTER_MIN_MAG_MIP_LINEAR,
        AddressU: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
        AddressV: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
        AddressW: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
        ShaderVisibility: D3D12_SHADER_VISIBILITY_PIXEL,
        MaxLOD: f32::MAX,
        ..Default::default()
    };
    let rs_desc = D3D12_ROOT_SIGNATURE_DESC {
        NumParameters: 1,
        pParameters: &param,
        NumStaticSamplers: 1,
        pStaticSamplers: &sampler,
        Flags: D3D12_ROOT_SIGNATURE_FLAG_NONE,
    };

    unsafe {
        let mut rs_blob: Option<ID3DBlob> = None;
        D3D12SerializeRootSignature(
            &rs_desc,
            D3D_ROOT_SIGNATURE_VERSION_1,
            &mut rs_blob,
            None,
        )
        .ok()?;
        let rs_blob = rs_blob?;
        let rs_slice = std::slice::from_raw_parts(
            rs_blob.GetBufferPointer().cast::<u8>(),
            rs_blob.GetBufferSize(),
        );
        let root_sig: ID3D12RootSignature = device.CreateRootSignature(0, rs_slice).ok()?;

        let mut pso_desc = D3D12_GRAPHICS_PIPELINE_STATE_DESC {
            pRootSignature: std::mem::ManuallyDrop::new(Some(root_sig.clone())),
            VS: D3D12_SHADER_BYTECODE {
                pShaderBytecode: vs.GetBufferPointer(),
                BytecodeLength: vs.GetBufferSize(),
            },
            PS: D3D12_SHADER_BYTECODE {
                pShaderBytecode: ps.GetBufferPointer(),
                BytecodeLength: ps.GetBufferSize(),
            },
            SampleMask: u32::MAX,
            RasterizerState: D3D12_RASTERIZER_DESC {
                FillMode: D3D12_FILL_MODE_SOLID,
                CullMode: D3D12_CULL_MODE_NONE,
                ..Default::default()
            },
            PrimitiveTopologyType: D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE,
            NumRenderTargets: 1,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            ..Default::default()
        };
        pso_desc.RTVFormats[0] = format;
        pso_desc.BlendState.RenderTarget[0] = D3D12_RENDER_TARGET_BLEND_DESC {
            BlendEnable: true.into(),
            // Canvas pixels are premultiplied BGRA (`pack_premul`): exact Porter-Duff source-over.
            SrcBlend: D3D12_BLEND_ONE,
            DestBlend: D3D12_BLEND_INV_SRC_ALPHA,
            BlendOp: D3D12_BLEND_OP_ADD,
            SrcBlendAlpha: D3D12_BLEND_ONE,
            DestBlendAlpha: D3D12_BLEND_INV_SRC_ALPHA,
            BlendOpAlpha: D3D12_BLEND_OP_ADD,
            RenderTargetWriteMask: D3D12_COLOR_WRITE_ENABLE_ALL.0 as u8,
            ..Default::default()
        };
        let pso_res: windows::core::Result<ID3D12PipelineState> =
            device.CreateGraphicsPipelineState(&pso_desc);
        std::mem::ManuallyDrop::drop(&mut pso_desc.pRootSignature);
        let pso = pso_res.ok()?;

        let srv_heap: ID3D12DescriptorHeap = device
            .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                NumDescriptors: QUAD_RING,
                Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                ..Default::default()
            })
            .ok()?;
        let rtv_heap: ID3D12DescriptorHeap = device
            .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                Type: D3D12_DESCRIPTOR_HEAP_TYPE_RTV,
                NumDescriptors: QUAD_RING,
                Flags: D3D12_DESCRIPTOR_HEAP_FLAG_NONE,
                ..Default::default()
            })
            .ok()?;
        let srv_step = device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV);
        let rtv_step = device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_RTV);

        Some(QuadPipeline {
            root_sig,
            pso,
            rtv_format: format,
            srv_heap,
            rtv_heap,
            srv_step,
            rtv_step,
            next: 0,
            device_ptr: windows::core::Interface::as_raw(device) as usize,
        })
    }
}

#[cfg(windows)]
fn create_postfx_pipeline(device: &ID3D12Device, format: DXGI_FORMAT) -> Option<QuadPipeline> {
    let vs = compile_hlsl_src(POSTFX_SHADER_SRC, s!("VSMain"), s!("vs_5_0"))?;
    let ps = compile_hlsl_src(POSTFX_SHADER_SRC, s!("PSMain"), s!("ps_5_0"))?;

    let range = D3D12_DESCRIPTOR_RANGE {
        RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_SRV,
        NumDescriptors: 1,
        BaseShaderRegister: 0,
        RegisterSpace: 0,
        OffsetInDescriptorsFromTableStart: 0,
    };
    let params = [
        D3D12_ROOT_PARAMETER {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
            Anonymous: D3D12_ROOT_PARAMETER_0 {
                Constants: D3D12_ROOT_CONSTANTS {
                    ShaderRegister: 0,
                    RegisterSpace: 0,
                    Num32BitValues: 8,
                },
            },
            ShaderVisibility: D3D12_SHADER_VISIBILITY_PIXEL,
        },
        D3D12_ROOT_PARAMETER {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
            Anonymous: D3D12_ROOT_PARAMETER_0 {
                DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE {
                    NumDescriptorRanges: 1,
                    pDescriptorRanges: &range,
                },
            },
            ShaderVisibility: D3D12_SHADER_VISIBILITY_PIXEL,
        },
    ];
    let sampler = D3D12_STATIC_SAMPLER_DESC {
        Filter: D3D12_FILTER_MIN_MAG_MIP_LINEAR,
        AddressU: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
        AddressV: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
        AddressW: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
        ShaderVisibility: D3D12_SHADER_VISIBILITY_PIXEL,
        MaxLOD: f32::MAX,
        ..Default::default()
    };
    let rs_desc = D3D12_ROOT_SIGNATURE_DESC {
        NumParameters: params.len() as u32,
        pParameters: params.as_ptr(),
        NumStaticSamplers: 1,
        pStaticSamplers: &sampler,
        Flags: D3D12_ROOT_SIGNATURE_FLAG_NONE,
    };

    unsafe {
        let mut rs_blob: Option<ID3DBlob> = None;
        D3D12SerializeRootSignature(
            &rs_desc,
            D3D_ROOT_SIGNATURE_VERSION_1,
            &mut rs_blob,
            None,
        )
        .ok()?;
        let rs_blob = rs_blob?;
        let rs_slice = std::slice::from_raw_parts(
            rs_blob.GetBufferPointer().cast::<u8>(),
            rs_blob.GetBufferSize(),
        );
        let root_sig: ID3D12RootSignature = device.CreateRootSignature(0, rs_slice).ok()?;

        let mut pso_desc = D3D12_GRAPHICS_PIPELINE_STATE_DESC {
            pRootSignature: std::mem::ManuallyDrop::new(Some(root_sig.clone())),
            VS: D3D12_SHADER_BYTECODE {
                pShaderBytecode: vs.GetBufferPointer(),
                BytecodeLength: vs.GetBufferSize(),
            },
            PS: D3D12_SHADER_BYTECODE {
                pShaderBytecode: ps.GetBufferPointer(),
                BytecodeLength: ps.GetBufferSize(),
            },
            SampleMask: u32::MAX,
            RasterizerState: D3D12_RASTERIZER_DESC {
                FillMode: D3D12_FILL_MODE_SOLID,
                CullMode: D3D12_CULL_MODE_NONE,
                ..Default::default()
            },
            PrimitiveTopologyType: D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE,
            NumRenderTargets: 1,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            ..Default::default()
        };
        pso_desc.RTVFormats[0] = format;
        pso_desc.BlendState.RenderTarget[0] = D3D12_RENDER_TARGET_BLEND_DESC {
            BlendEnable: false.into(),
            RenderTargetWriteMask: D3D12_COLOR_WRITE_ENABLE_ALL.0 as u8,
            ..Default::default()
        };
        let pso_res: windows::core::Result<ID3D12PipelineState> =
            device.CreateGraphicsPipelineState(&pso_desc);
        std::mem::ManuallyDrop::drop(&mut pso_desc.pRootSignature);
        let pso = pso_res.ok()?;

        let srv_heap: ID3D12DescriptorHeap = device
            .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                NumDescriptors: QUAD_RING,
                Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                ..Default::default()
            })
            .ok()?;
        let rtv_heap: ID3D12DescriptorHeap = device
            .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                Type: D3D12_DESCRIPTOR_HEAP_TYPE_RTV,
                NumDescriptors: QUAD_RING,
                Flags: D3D12_DESCRIPTOR_HEAP_FLAG_NONE,
                ..Default::default()
            })
            .ok()?;
        let srv_step = device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV);
        let rtv_step = device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_RTV);

        Some(QuadPipeline {
            root_sig,
            pso,
            rtv_format: format,
            srv_heap,
            rtv_heap,
            srv_step,
            rtv_step,
            next: 0,
            device_ptr: windows::core::Interface::as_raw(device) as usize,
        })
    }
}

/// Normalizes typeless swapchain backbuffer formats to a concrete RTV/SRV/PSO-compatible format
/// so SDR, sRGB, typeless, HDR10 (`R10G10B10A2_UNORM`), and scRGB (`R16G16B16A16_FLOAT`) games
/// all render without `CreateGraphicsPipelineState` or `CreateRenderTargetView` failures.
#[cfg(windows)]
pub fn normalize_rtv_format(fmt: DXGI_FORMAT) -> DXGI_FORMAT {
    match fmt {
        DXGI_FORMAT_R8G8B8A8_TYPELESS => DXGI_FORMAT_R8G8B8A8_UNORM,
        DXGI_FORMAT_B8G8R8A8_TYPELESS => DXGI_FORMAT_B8G8R8A8_UNORM,
        DXGI_FORMAT_R10G10B10A2_TYPELESS => DXGI_FORMAT_R10G10B10A2_UNORM,
        DXGI_FORMAT_R16G16B16A16_TYPELESS => DXGI_FORMAT_R16G16B16A16_FLOAT,
        other => other,
    }
}

/// Alpha-blends `texture` fullscreen onto `back` (`D3D12_RESOURCE_STATE_RENDER_TARGET`).
#[cfg(windows)]
pub fn record_fullscreen_quad(
    device: &ID3D12Device,
    list: &ID3D12GraphicsCommandList,
    back: &ID3D12Resource,
    texture: &ID3D12Resource,
    tex_format: DXGI_FORMAT,
) -> bool {
    let dev_ptr = windows::core::Interface::as_raw(device) as usize;
    let back_desc = unsafe { back.GetDesc() };
    let rtv_fmt = normalize_rtv_format(back_desc.Format);
    let mut guard = PIPELINE.lock().unwrap_or_else(|e| e.into_inner());
    guard.retain(|p| p.device_ptr == dev_ptr);
    let idx = if let Some(i) = guard.iter().position(|p| p.rtv_format == rtv_fmt) {
        i
    } else {
        let Some(new_p) = create_pipeline(device, rtv_fmt) else {
            return false;
        };
        guard.push(new_p);
        guard.len() - 1
    };
    let pipe = &mut guard[idx];
    let slot = pipe.next % QUAD_RING;
    pipe.next = pipe.next.wrapping_add(1);

    unsafe {
        let srv_desc = D3D12_SHADER_RESOURCE_VIEW_DESC {
            Format: normalize_rtv_format(tex_format),
            ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
            Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
            Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                Texture2D: D3D12_TEX2D_SRV {
                    MipLevels: 1,
                    ..Default::default()
                },
            },
        };
        let rtv_desc = D3D12_RENDER_TARGET_VIEW_DESC {
            Format: pipe.rtv_format,
            ViewDimension: D3D12_RTV_DIMENSION_TEXTURE2D,
            Anonymous: D3D12_RENDER_TARGET_VIEW_DESC_0 {
                Texture2D: D3D12_TEX2D_RTV {
                    MipSlice: 0,
                    PlaneSlice: 0,
                },
            },
        };
        let srv_cpu = D3D12_CPU_DESCRIPTOR_HANDLE {
            ptr: pipe.srv_heap.GetCPUDescriptorHandleForHeapStart().ptr
                + (slot * pipe.srv_step) as usize,
        };
        let srv_gpu = D3D12_GPU_DESCRIPTOR_HANDLE {
            ptr: pipe.srv_heap.GetGPUDescriptorHandleForHeapStart().ptr
                + u64::from(slot * pipe.srv_step),
        };
        let rtv_cpu = D3D12_CPU_DESCRIPTOR_HANDLE {
            ptr: pipe.rtv_heap.GetCPUDescriptorHandleForHeapStart().ptr
                + (slot * pipe.rtv_step) as usize,
        };
        device.CreateShaderResourceView(texture, Some(&srv_desc), srv_cpu);
        device.CreateRenderTargetView(back, Some(&rtv_desc), rtv_cpu);

        let vp = D3D12_VIEWPORT {
            TopLeftX: 0.0,
            TopLeftY: 0.0,
            Width: back_desc.Width as f32,
            Height: back_desc.Height as f32,
            MinDepth: 0.0,
            MaxDepth: 1.0,
        };
        let sc = windows::Win32::Foundation::RECT {
            left: 0,
            top: 0,
            right: back_desc.Width as i32,
            bottom: back_desc.Height as i32,
        };
        list.OMSetRenderTargets(1, Some(&rtv_cpu), false, None);
        list.RSSetViewports(&[vp]);
        list.RSSetScissorRects(&[sc]);
        list.SetGraphicsRootSignature(&pipe.root_sig);
        list.SetPipelineState(&pipe.pso);
        let heaps = [Some(pipe.srv_heap.clone())];
        list.SetDescriptorHeaps(&heaps);
        list.SetGraphicsRootDescriptorTable(0, srv_gpu);
        list.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
        list.DrawInstanced(3, 1, 0, 0);
    }
    true
}

/// Records the GotTwoApples Vision Hax / Color Grading fullscreen shader pass from
/// `scene` (`PIXEL_SHADER_RESOURCE`) into `back` (`RENDER_TARGET`).
#[cfg(windows)]
pub fn record_postfx(
    device: &ID3D12Device,
    list: &ID3D12GraphicsCommandList,
    back: &ID3D12Resource,
    scene: &ID3D12Resource,
    scene_format: DXGI_FORMAT,
    params: super::postfx::PostFxParams,
) -> bool {
    let dev_ptr = windows::core::Interface::as_raw(device) as usize;
    let back_desc = unsafe { back.GetDesc() };
    let rtv_fmt = normalize_rtv_format(back_desc.Format);
    let mut guard = POSTFX_PIPELINE.lock().unwrap_or_else(|e| e.into_inner());
    guard.retain(|p| p.device_ptr == dev_ptr);
    let idx = if let Some(i) = guard.iter().position(|p| p.rtv_format == rtv_fmt) {
        i
    } else {
        let Some(new_p) = create_postfx_pipeline(device, rtv_fmt) else {
            return false;
        };
        guard.push(new_p);
        guard.len() - 1
    };
    let pipe = &mut guard[idx];
    let slot = pipe.next % QUAD_RING;
    pipe.next = pipe.next.wrapping_add(1);

    unsafe {
        let srv_desc = D3D12_SHADER_RESOURCE_VIEW_DESC {
            Format: normalize_rtv_format(scene_format),
            ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
            Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
            Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                Texture2D: D3D12_TEX2D_SRV {
                    MipLevels: 1,
                    ..Default::default()
                },
            },
        };
        let rtv_desc = D3D12_RENDER_TARGET_VIEW_DESC {
            Format: pipe.rtv_format,
            ViewDimension: D3D12_RTV_DIMENSION_TEXTURE2D,
            Anonymous: D3D12_RENDER_TARGET_VIEW_DESC_0 {
                Texture2D: D3D12_TEX2D_RTV {
                    MipSlice: 0,
                    PlaneSlice: 0,
                },
            },
        };
        let srv_cpu = D3D12_CPU_DESCRIPTOR_HANDLE {
            ptr: pipe.srv_heap.GetCPUDescriptorHandleForHeapStart().ptr
                + (slot * pipe.srv_step) as usize,
        };
        let srv_gpu = D3D12_GPU_DESCRIPTOR_HANDLE {
            ptr: pipe.srv_heap.GetGPUDescriptorHandleForHeapStart().ptr
                + u64::from(slot * pipe.srv_step),
        };
        let rtv_cpu = D3D12_CPU_DESCRIPTOR_HANDLE {
            ptr: pipe.rtv_heap.GetCPUDescriptorHandleForHeapStart().ptr
                + (slot * pipe.rtv_step) as usize,
        };
        device.CreateShaderResourceView(scene, Some(&srv_desc), srv_cpu);
        device.CreateRenderTargetView(back, Some(&rtv_desc), rtv_cpu);

        let vp = D3D12_VIEWPORT {
            TopLeftX: 0.0,
            TopLeftY: 0.0,
            Width: back_desc.Width as f32,
            Height: back_desc.Height as f32,
            MinDepth: 0.0,
            MaxDepth: 1.0,
        };
        let sc = windows::Win32::Foundation::RECT {
            left: 0,
            top: 0,
            right: back_desc.Width as i32,
            bottom: back_desc.Height as i32,
        };
        list.OMSetRenderTargets(1, Some(&rtv_cpu), false, None);
        list.RSSetViewports(&[vp]);
        list.RSSetScissorRects(&[sc]);
        list.SetGraphicsRootSignature(&pipe.root_sig);
        list.SetPipelineState(&pipe.pso);
        let heaps = [Some(pipe.srv_heap.clone())];
        list.SetDescriptorHeaps(&heaps);
        list.SetGraphicsRoot32BitConstants(0, 8, (&params as *const super::postfx::PostFxParams).cast(), 0);
        list.SetGraphicsRootDescriptorTable(1, srv_gpu);
        list.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
        list.DrawInstanced(3, 1, 0, 0);
    }
    true
}

#[cfg(windows)]
fn quad_barrier(
    res: &ID3D12Resource,
    before: D3D12_RESOURCE_STATES,
    after: D3D12_RESOURCE_STATES,
) -> D3D12_RESOURCE_BARRIER {
    D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
        Anonymous: D3D12_RESOURCE_BARRIER_0 {
            Transition: std::mem::ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                pResource: std::mem::ManuallyDrop::new(Some(res.clone())),
                Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                StateBefore: before,
                StateAfter: after,
            }),
        },
    }
}

/// Copies `back` (which MUST be in `RENDER_TARGET` state) into a lazily allocated
/// SRV-readable scratch texture and applies the Vision Hax / Color Grading shader
/// back onto `back`, leaving `back` in `RENDER_TARGET` state. Works for ALL swapchain
/// paths (single-plane, 2-plane composed, DLAA, and `DENY_SHADER_RESOURCE` sources).
#[cfg(windows)]
pub fn record_postfx_on_backbuffer(
    device: &ID3D12Device,
    list: &ID3D12GraphicsCommandList,
    back: &ID3D12Resource,
    format: DXGI_FORMAT,
    params: super::postfx::PostFxParams,
) -> bool {
    let dev_ptr = windows::core::Interface::as_raw(device) as usize;
    let back_desc = unsafe { back.GetDesc() };
    let srv_fmt = normalize_rtv_format(if format == DXGI_FORMAT_UNKNOWN {
        back_desc.Format
    } else {
        format
    });

    let mut scratch_guard = POSTFX_SCRATCH.lock().unwrap_or_else(|e| e.into_inner());
    scratch_guard.retain(|s| s.device_ptr == dev_ptr);
    let s_idx = if let Some(i) = scratch_guard
        .iter()
        .position(|s| s.width == back_desc.Width && s.height == back_desc.Height && s.format == srv_fmt)
    {
        i
    } else {
        let heap = D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_DEFAULT,
            ..Default::default()
        };
        let tex_desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: back_desc.Width,
            Height: back_desc.Height,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: srv_fmt,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
            Flags: D3D12_RESOURCE_FLAG_NONE,
            ..Default::default()
        };
        let mut tex: Option<ID3D12Resource> = None;
        let ok = unsafe {
            device.CreateCommittedResource(
                &heap,
                D3D12_HEAP_FLAG_NONE,
                &tex_desc,
                D3D12_RESOURCE_STATE_COPY_DEST,
                None,
                &mut tex,
            )
        };
        match (ok, tex) {
            (Ok(()), Some(t)) => {
                if scratch_guard.len() >= 4 {
                    scratch_guard.remove(0);
                }
                scratch_guard.push(ScratchCopy {
                    tex: t,
                    width: back_desc.Width,
                    height: back_desc.Height,
                    format: srv_fmt,
                    device_ptr: dev_ptr,
                });
                scratch_guard.len() - 1
            }
            (Err(e), _) => {
                tracing::warn!(error = %e, "GotTwoApples Vision Hax scratch copy creation failed");
                return false;
            }
            _ => return false,
        }
    };
    let scratch = &scratch_guard[s_idx];

    unsafe {
        let mut b_to_src = quad_barrier(
            back,
            D3D12_RESOURCE_STATE_RENDER_TARGET,
            D3D12_RESOURCE_STATE_COPY_SOURCE,
        );
        list.ResourceBarrier(std::slice::from_ref(&b_to_src));
        std::mem::ManuallyDrop::drop(&mut (*b_to_src.Anonymous.Transition).pResource);

        list.CopyResource(&scratch.tex, back);

        let mut b_pair = [
            quad_barrier(
                back,
                D3D12_RESOURCE_STATE_COPY_SOURCE,
                D3D12_RESOURCE_STATE_RENDER_TARGET,
            ),
            quad_barrier(
                &scratch.tex,
                D3D12_RESOURCE_STATE_COPY_DEST,
                D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE,
            ),
        ];
        list.ResourceBarrier(&b_pair);
        for b in &mut b_pair {
            std::mem::ManuallyDrop::drop(&mut (*b.Anonymous.Transition).pResource);
        }
    }

    let ok = record_postfx(device, list, back, &scratch.tex, srv_fmt, params);

    unsafe {
        let mut s_to_dst = quad_barrier(
            &scratch.tex,
            D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE,
            D3D12_RESOURCE_STATE_COPY_DEST,
        );
        list.ResourceBarrier(std::slice::from_ref(&s_to_dst));
        std::mem::ManuallyDrop::drop(&mut (*s_to_dst.Anonymous.Transition).pResource);
    }
    ok
}
