//! Stateless rendering data derived from a canonical `fret_render::DrawList`.

mod atlas;
mod builder;
mod paint;
mod shader;
mod types;

pub use builder::PacketBuilder;
pub use shader::fret_render_shader_module;
pub use types::*;
