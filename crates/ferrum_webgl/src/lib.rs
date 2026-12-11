//! Scratch-built pure-Rust GLSL ES 1.00 / 3.00 Shader Compiler and 3D WebGL 1/2 Pipeline.

pub mod constants;
pub mod context;
pub mod glsl;

pub use constants::*;
pub use context::WebGlContext;
pub use glsl::{compile_glsl, CompiledShader, GlslType, GlslVal, ShaderStage};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_webgl_3d_glsl_shaders_depth_test_and_uniform_matrix() {
        let mut gl = WebGlContext::new(64, 64);
        gl.clear_color(0.05, 0.05, 0.1, 1.0);
        gl.enable(DEPTH_TEST);
        gl.clear(COLOR_BUFFER_BIT | DEPTH_BUFFER_BIT);

        let vs_src = r#"
            precision mediump float;
            attribute vec3 a_pos;
            attribute vec3 a_color;
            uniform mat4 u_mvp;
            varying vec3 v_color;
            void main() {
                v_color = a_color;
                gl_Position = u_mvp * vec4(a_pos, 1.0);
            }
        "#;
        let fs_src = r#"
            precision mediump float;
            varying vec3 v_color;
            uniform float u_gain;
            void main() {
                vec3 lit = clamp(v_color * u_gain, 0.0, 1.0);
                gl_FragColor = vec4(lit, 1.0);
            }
        "#;

        let vs = gl.create_shader(VERTEX_SHADER).unwrap();
        gl.shader_source(vs, vs_src);
        assert!(gl.compile_shader(vs), "VS compile failed");

        let fs = gl.create_shader(FRAGMENT_SHADER).unwrap();
        gl.shader_source(fs, fs_src);
        assert!(gl.compile_shader(fs), "FS compile failed");

        let prog = gl.create_program();
        gl.attach_shader(prog, vs);
        gl.attach_shader(prog, fs);
        assert!(gl.link_program(prog), "Program link failed");
        gl.use_program(Some(prog));

        let u_mvp = gl.get_uniform_location(prog, "u_mvp").unwrap();
        let u_gain = gl.get_uniform_location(prog, "u_gain").unwrap();
        gl.set_uniform(
            u_mvp,
            GlslVal::Mat4([
                1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0,
            ]),
        );
        gl.set_uniform(u_gain, GlslVal::Float(1.0));

        // Two overlapping triangles:
        // Triangle 1 (far, z = 0.5, pure Blue)
        // Triangle 2 (near, z = -0.5, pure Red) -> should win depth test at center (32, 32)!
        let verts: [f32; 36] = [
            // Far blue triangle
            -0.8, -0.8, 0.5, 0.0, 0.0, 1.0,
             0.8, -0.8, 0.5, 0.0, 0.0, 1.0,
             0.0,  0.8, 0.5, 0.0, 0.0, 1.0,
            // Near red triangle
            -0.6, -0.6, -0.5, 1.0, 0.0, 0.0,
             0.6, -0.6, -0.5, 1.0, 0.0, 0.0,
             0.0,  0.6, -0.5, 1.0, 0.0, 0.0,
        ];
        let mut raw_bytes = Vec::with_capacity(verts.len() * 4);
        for f in verts {
            raw_bytes.extend_from_slice(&f.to_le_bytes());
        }

        let vbo = gl.create_buffer();
        gl.bind_buffer(ARRAY_BUFFER, Some(vbo));
        gl.buffer_data(ARRAY_BUFFER, &raw_bytes);

        let loc_pos = gl.get_attrib_location(prog, "a_pos") as u32;
        let loc_col = gl.get_attrib_location(prog, "a_color") as u32;
        gl.enable_vertex_attrib_array(loc_pos);
        gl.vertex_attrib_pointer(loc_pos, 3, FLOAT, false, 24, 0);
        gl.enable_vertex_attrib_array(loc_col);
        gl.vertex_attrib_pointer(loc_col, 3, FLOAT, false, 24, 12);

        gl.draw_arrays(TRIANGLES, 0, 6);

        let center_idx = (32 * 64 + 32) * 4;
        let center_px = &gl.color_buffer[center_idx..center_idx + 4];
        assert_eq!(center_px, &[255, 0, 0, 255], "Near red triangle must win depth test");
    }
}
