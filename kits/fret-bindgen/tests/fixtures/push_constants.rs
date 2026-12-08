#[repr(C, align(16))]
#[derive(::core::fmt::Debug, ::core::clone::Clone, ::core::marker::Copy, ::core::default::Default)]
pub struct Block {
    ready: ::core::primitive::u32,
    __pad_4: [u8; 4],
    counter: ::core::primitive::u64,
    uv: [::core::primitive::f32; 2],
    __pad_24: [u8; 8],
    position: [::core::primitive::f32; 3],
    active: ::core::primitive::u32,
    tint: [::core::primitive::f32; 4],
    weight: ::core::primitive::f64,
    __pad_72: [u8; 8],
    rotation: [::core::primitive::f32; 4],
    armed: ::core::primitive::u32,
    __pad_100: [u8; 12],
}

impl Block {
    /// Marks every authored field for an initial upload.
    pub const ALL_DIRTY: u64 = 511;

    pub fn get_ready(&self) -> ::core::primitive::bool {
        self.ready != 0
    }

    pub fn set_ready(&mut self, value: ::core::primitive::bool, dirty: &mut u64) {
        let value = ::core::primitive::u32::from(value);
        if self.ready != value {
            self.ready = value;
            *dirty |= 0x1;
        }
    }

    pub fn get_counter(&self) -> ::core::primitive::u64 {
        self.counter
    }

    pub fn set_counter(&mut self, value: ::core::primitive::u64, dirty: &mut u64) {
        if self.counter != value {
            self.counter = value;
            *dirty |= 0x2;
        }
    }

    pub fn get_uv(&self) -> [::core::primitive::f32; 2] {
        self.uv
    }

    pub fn set_uv(&mut self, value: [::core::primitive::f32; 2], dirty: &mut u64) {
        if self.uv.map(::core::primitive::f32::to_bits) != value.map(::core::primitive::f32::to_bits) {
            self.uv = value;
            *dirty |= 0x4;
        }
    }

    pub fn get_position(&self) -> [::core::primitive::f32; 3] {
        self.position
    }

    pub fn set_position(&mut self, value: [::core::primitive::f32; 3], dirty: &mut u64) {
        if self.position.map(::core::primitive::f32::to_bits) != value.map(::core::primitive::f32::to_bits) {
            self.position = value;
            *dirty |= 0x8;
        }
    }

    pub fn get_active(&self) -> ::core::primitive::bool {
        self.active != 0
    }

    pub fn set_active(&mut self, value: ::core::primitive::bool, dirty: &mut u64) {
        let value = ::core::primitive::u32::from(value);
        if self.active != value {
            self.active = value;
            *dirty |= 0x10;
        }
    }

    pub fn get_tint(&self) -> ::fret_render::Color {
        let [red, green, blue, alpha] = self.tint;
        ::fret_render::Color::from_linear(red, green, blue, alpha)
    }

    pub fn set_tint(&mut self, value: ::fret_render::Color, dirty: &mut u64) {
        let value = value.to_array();
        if self.tint.map(::core::primitive::f32::to_bits) != value.map(::core::primitive::f32::to_bits) {
            self.tint = value;
            *dirty |= 0x20;
        }
    }

    pub fn get_weight(&self) -> ::core::primitive::f64 {
        self.weight
    }

    pub fn set_weight(&mut self, value: ::core::primitive::f64, dirty: &mut u64) {
        if self.weight.to_bits() != value.to_bits() {
            self.weight = value;
            *dirty |= 0x40;
        }
    }

    pub fn get_rotation(&self) -> [::core::primitive::f32; 4] {
        self.rotation
    }

    pub fn set_rotation(&mut self, value: [::core::primitive::f32; 4], dirty: &mut u64) {
        if self.rotation.map(::core::primitive::f32::to_bits) != value.map(::core::primitive::f32::to_bits) {
            self.rotation = value;
            *dirty |= 0x80;
        }
    }

    pub fn get_armed(&self) -> ::core::primitive::bool {
        self.armed != 0
    }

    pub fn set_armed(&mut self, value: ::core::primitive::bool, dirty: &mut u64) {
        let value = ::core::primitive::u32::from(value);
        if self.armed != value {
            self.armed = value;
            *dirty |= 0x100;
        }
    }
}
