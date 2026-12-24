//! Platform-agnostic desktop theme value types.
//!
//! OS-specific theme and font discovery lives under [`crate::platform`].

/// Parsed RGB color (`0..=255`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rgb {
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

impl Rgb {
    pub const fn new(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b }
    }

    pub const fn to_u32(self) -> u32 {
        ((self.r as u32) << 16) | ((self.g as u32) << 8) | (self.b as u32)
    }

    /// Relative luminance approximation in `0.0..=1.0` to classify light vs. dark themes.
    pub fn is_dark(self) -> bool {
        let luma = 0.2126 * (self.r as f32 / 255.0)
            + 0.7152 * (self.g as f32 / 255.0)
            + 0.0722 * (self.b as f32 / 255.0);
        luma < 0.5
    }
}

/// Optional desktop palette and system UI font provided by the platform layer.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SystemTheme {
    pub dark_mode: Option<bool>,
    pub background: Option<Rgb>,
    pub foreground: Option<Rgb>,
    pub surface: Option<Rgb>,
    pub border: Option<Rgb>,
    pub accent: Option<Rgb>,
    pub accent_foreground: Option<Rgb>,
    pub success: Option<Rgb>,
    pub warning: Option<Rgb>,
    pub danger: Option<Rgb>,
    pub font_family: Option<String>,
}

impl SystemTheme {
    /// Returns `true` if at least a window background and foreground color were discovered.
    pub fn has_palette(&self) -> bool {
        self.background.is_some() && self.foreground.is_some()
    }
}
