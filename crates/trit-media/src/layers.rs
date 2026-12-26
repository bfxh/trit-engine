//! Multi-layer image compositing: blend modes, placement, groups, per-layer
//! analytic/brush/lasso masks and a digest-keyed composite cache.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};

use crate::effects::ImageDocument;
use crate::image::{MediaError, RgbaImage};

mod composite;
mod document;
mod layer;
mod mask;
mod mask_raster;
mod types;

use self::composite::*;
pub use self::document::{CacheStats, CompositeCache, CompositeDocument};
pub use self::layer::{CompositeLayer, LayerGroup};
#[allow(unused_imports)]
use self::mask::*;
pub use self::mask::{LayerMask, MaskKind, MaskStroke};
use self::mask_raster::*;
use self::types::*;
pub use self::types::{
    BlendMode, LayerFit, LayerPlacement, MAX_BRUSH_STROKES, MAX_GROUPS, MAX_LAYERS, MAX_MASK_POINTS,
};

#[cfg(test)]
mod tests;
