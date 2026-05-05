//! Cat color theme system

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Rgb(pub u8, pub u8, pub u8);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CatColorMap {
    pub primary: Rgb,
    pub secondary: Rgb,
    pub accent: Rgb,
}

impl CatColorMap {
    pub const ORANGE: CatColorMap = CatColorMap {
        primary: Rgb(230, 150, 50),
        secondary: Rgb(248, 205, 130),
        accent: Rgb(240, 150, 150),
    };
    pub const BLACK: CatColorMap = CatColorMap {
        primary: Rgb(45, 45, 50),
        secondary: Rgb(85, 85, 90),
        accent: Rgb(180, 90, 100),
    };
    pub const WHITE: CatColorMap = CatColorMap {
        primary: Rgb(220, 218, 215),
        secondary: Rgb(248, 246, 244),
        accent: Rgb(230, 160, 165),
    };
    pub const GRAY: CatColorMap = CatColorMap {
        primary: Rgb(135, 135, 140),
        secondary: Rgb(178, 178, 182),
        accent: Rgb(190, 125, 130),
    };
    pub const TUXEDO: CatColorMap = CatColorMap {
        primary: Rgb(35, 35, 40),
        secondary: Rgb(238, 238, 235),
        accent: Rgb(200, 120, 125),
    };

    pub const DEFAULT: CatColorMap = Self::ORANGE;
    pub const ALL: [CatColorMap; 5] = [Self::ORANGE, Self::BLACK, Self::WHITE, Self::GRAY, Self::TUXEDO];
    pub const NAMES: [&'static str; 5] = ["orange", "black", "white", "gray", "tuxedo"];
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PetMood {
    Idle,
    Happy,
    Curious,
    Focused,
    Alert,
    Scared,
    Sleepy,
}
