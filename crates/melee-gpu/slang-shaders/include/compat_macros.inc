// SPDX-License-Identifier: GPL-3.0-or-later
//
// melee-hd's own file, not slang-shaders': it stands in for slang-shaders' include of this name,
// which states no license, so the bundled crt-royale passes that include it build unchanged.
// It holds only the names those passes use, mapping the HLSL/Cg spellings they're written in
// to GLSL's.

// Vector, boolean and matrix types.
#define float2 vec2
#define float3 vec3
#define float4 vec4
#define bool2 bvec2
#define bool3 bvec3
#define bool4 bvec4
#define float2x2 mat2x2
#define float3x3 mat3x3
#define float4x3 mat4x3

// Functions. HLSL's mul(m, v) is GLSL's v * m with the passes' row-vector matrices.
#define mul(a, b) (b * a)
#define lerp(a, b, t) mix(a, b, t)
#define frac(x) (fract(x))
#define fmod(x, y) mod(x, y)
#define atan2(y, x) atan(y, x)
#define rsqrt(x) inversesqrt(x)
#define ddx(v) dFdx(v)
#define ddy(v) dFdy(v)

// Qualifiers GLSL doesn't take where the passes write them.
#define static
#define inline
#define const

// Cg's input structure and its sizes, as slang's uniforms.
#define IN params
#define texture_size SourceSize.xy
#define video_size SourceSize.xy
#define output_size OutputSize.xy
#define frame_count FrameCount
