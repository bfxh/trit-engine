//! Cache stats, composite cache and `CompositeDocument`.
//!
//! Split out of `layers.rs` in round 107; same code, own module.

use super::*;

/// Cache statistics for a [`CompositeCache`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CacheStats {
    /// Number of layer edit bakes served from cache.
    pub edited_hits: u64,
    /// Number of layer edit bakes computed and cached.
    pub edited_misses: u64,
    /// Number of raster mask builds served from cache.
    pub mask_hits: u64,
    /// Number of raster mask builds computed and cached.
    pub mask_misses: u64,
    /// Number of isolated group composites served from cache.
    pub group_hits: u64,
    /// Number of isolated group composites computed and cached.
    pub group_misses: u64,
}

/// Digest-keyed cache for layer edit bakes, rasterized brush/lasso masks and
/// isolated group composites. Pass it to [`CompositeDocument::bake_with_cache`]
/// across frames; entries are reused while their digests are unchanged and
/// stale entries are simply never hit again.
#[derive(Clone, Debug, Default)]
pub struct CompositeCache {
    pub(super) edited: HashMap<u64, RgbaImage>,
    pub(super) masks: HashMap<u64, Vec<f32>>,
    pub(super) groups: HashMap<u64, RgbaImage>,
    pub(super) stats: CacheStats,
}

impl CompositeCache {
    /// Empty cache.
    pub fn new() -> Self {
        Self::default()
    }

    /// Current hit/miss statistics.
    pub fn stats(&self) -> CacheStats {
        self.stats
    }

    /// Number of cached edited layer images.
    pub fn edited_len(&self) -> usize {
        self.edited.len()
    }

    /// Number of cached raster masks.
    pub fn mask_len(&self) -> usize {
        self.masks.len()
    }

    /// Number of cached group composites.
    pub fn group_len(&self) -> usize {
        self.groups.len()
    }

    /// Clears cached images/masks and resets statistics.
    pub fn clear(&mut self) {
        self.edited.clear();
        self.masks.clear();
        self.groups.clear();
        self.stats = CacheStats::default();
    }
}

/// Multi-layer image document. `layers[0]` is the bottom/base layer; later
/// layers are composited on top in order. The output canvas size is the
/// cropped size of `layers[0]`. Layers referencing a valid group index are
/// composited in isolation as a group (at the position of the group's first
/// member) and then blended onto the main canvas with the group's settings.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct CompositeDocument {
    /// Layers bottom-to-top (`layers[0]` defines the canvas size).
    pub layers: Vec<CompositeLayer>,
    /// Isolated layer groups referenced by `CompositeLayer::group`.
    pub groups: Vec<LayerGroup>,
}

impl CompositeDocument {
    /// Maximum layer count.
    pub const MAX_LAYERS: usize = MAX_LAYERS;
    /// Maximum group count.
    pub const MAX_GROUPS: usize = MAX_GROUPS;

    /// Empty document.
    pub fn new() -> Self {
        Self::default()
    }

    /// Document with a single base layer.
    pub fn single(name: impl Into<String>, source: RgbaImage) -> Self {
        Self {
            layers: vec![CompositeLayer::new(name, source)],
            groups: Vec::new(),
        }
    }

    /// Appends a visible layer on top, returning its index.
    pub fn add_layer(
        &mut self,
        name: impl Into<String>,
        source: RgbaImage,
    ) -> Result<usize, MediaError> {
        if self.layers.len() >= Self::MAX_LAYERS {
            return Err(MediaError::InvalidEdit(format!(
                "layer limit reached ({})",
                Self::MAX_LAYERS
            )));
        }
        self.layers.push(CompositeLayer::new(name, source));
        Ok(self.layers.len() - 1)
    }

    /// Removes layer `index`; the last remaining layer cannot be removed.
    pub fn remove_layer(&mut self, index: usize) -> Result<CompositeLayer, MediaError> {
        if index >= self.layers.len() {
            return Err(MediaError::InvalidEdit(format!(
                "layer index {index} out of range ({})",
                self.layers.len()
            )));
        }
        if self.layers.len() <= 1 {
            return Err(MediaError::InvalidEdit(
                "cannot remove the last layer".to_owned(),
            ));
        }
        Ok(self.layers.remove(index))
    }

    /// Moves a layer from `from` to `to` (bottom-to-top indices).
    pub fn move_layer(&mut self, from: usize, to: usize) -> Result<(), MediaError> {
        let len = self.layers.len();
        if from >= len || to >= len {
            return Err(MediaError::InvalidEdit(format!(
                "layer move {from}->{to} out of range ({len})"
            )));
        }
        let layer = self.layers.remove(from);
        self.layers.insert(to, layer);
        Ok(())
    }

    /// Adds a new group, returning its index.
    pub fn add_group(&mut self, name: impl Into<String>) -> Result<usize, MediaError> {
        if self.groups.len() >= Self::MAX_GROUPS {
            return Err(MediaError::InvalidEdit(format!(
                "group limit reached ({})",
                Self::MAX_GROUPS
            )));
        }
        self.groups.push(LayerGroup::new(name));
        Ok(self.groups.len() - 1)
    }

    /// Removes group `index`; member layers become ungrouped and higher group
    /// indices are shifted down.
    pub fn remove_group(&mut self, index: usize) -> Result<LayerGroup, MediaError> {
        if index >= self.groups.len() {
            return Err(MediaError::InvalidEdit(format!(
                "group index {index} out of range ({})",
                self.groups.len()
            )));
        }
        let removed = self.groups.remove(index);
        for layer in &mut self.layers {
            layer.group = match layer.group {
                Some(group) if group == index => None,
                Some(group) if group > index => Some(group - 1),
                other => other,
            };
        }
        Ok(removed)
    }

    /// Assigns layer `layer` to group `group` (or `None` to ungroup).
    pub fn assign_layer_to_group(
        &mut self,
        layer: usize,
        group: Option<usize>,
    ) -> Result<(), MediaError> {
        let Some(entry) = self.layers.get_mut(layer) else {
            return Err(MediaError::InvalidEdit(format!(
                "layer index {layer} out of range ({})",
                self.layers.len()
            )));
        };
        if let Some(group) = group {
            if group >= self.groups.len() {
                return Err(MediaError::InvalidEdit(format!(
                    "group index {group} out of range ({})",
                    self.groups.len()
                )));
            }
        }
        entry.group = group;
        Ok(())
    }

    /// Composite canvas size (cropped size of the bottom layer), or `None`
    /// for an empty document.
    pub fn canvas_size(&self) -> Option<(u32, u32)> {
        self.layers.first().map(CompositeLayer::cropped_size)
    }

    /// Composites all visible layers and groups bottom-to-top with per-layer
    /// opacity, blend mode, placement and mask. Uses a temporary cache.
    pub fn bake(&self) -> Result<RgbaImage, MediaError> {
        let mut cache = CompositeCache::new();
        self.bake_with_cache(&mut cache)
    }

    /// Composites all visible layers and groups using `cache` for layer edit
    /// bakes, brush/lasso mask rasters and isolated group composites.
    pub fn bake_with_cache(&self, cache: &mut CompositeCache) -> Result<RgbaImage, MediaError> {
        let Some((canvas_w, canvas_h)) = self.canvas_size() else {
            return Err(MediaError::InvalidEdit(
                "composite document has no layers".to_owned(),
            ));
        };
        let count = (canvas_w as usize) * (canvas_h as usize);
        let mut main = vec![[0.0f32; 4]; count];
        let mut processed_groups = vec![false; self.groups.len()];
        for layer in &self.layers {
            if let Some(group_index) = layer.group.filter(|index| *index < self.groups.len()) {
                if processed_groups[group_index] {
                    continue;
                }
                processed_groups[group_index] = true;
                let group = self.groups[group_index].clamped();
                if !group.visible || group.opacity <= 0.0 {
                    continue;
                }
                let members: Vec<&CompositeLayer> = self
                    .layers
                    .iter()
                    .filter(|member| member.group == Some(group_index))
                    .collect();
                if members.is_empty() {
                    continue;
                }
                let group_image =
                    self.group_composite_cached(&members, canvas_w, canvas_h, cache)?;
                let group_mask = group.mask.clamped();
                let mask_raster = raster_for_mask(&group_mask, canvas_w, canvas_h, cache);
                for y in 0..canvas_h {
                    let ny = (y as f32 + 0.5) / canvas_h as f32;
                    for x in 0..canvas_w {
                        let index = (y as usize) * (canvas_w as usize) + x as usize;
                        let pixel = group_image.pixel(x, y);
                        let alpha = f32::from(pixel[3]) / 255.0;
                        if alpha <= 0.0 {
                            continue;
                        }
                        let mask_factor = match mask_raster.as_deref() {
                            Some(buffer) => buffer[index],
                            None => {
                                let nx = (x as f32 + 0.5) / canvas_w as f32;
                                group_mask.factor_at(nx, ny)
                            }
                        };
                        let effective_alpha = alpha * group.opacity * mask_factor;
                        if effective_alpha <= 0.0 {
                            continue;
                        }
                        let source_rgb = [
                            f32::from(pixel[0]) / 255.0,
                            f32::from(pixel[1]) / 255.0,
                            f32::from(pixel[2]) / 255.0,
                        ];
                        main[index] =
                            composite_pixel(main[index], source_rgb, effective_alpha, group.blend);
                    }
                }
                continue;
            }
            if !layer.visible || !layer.opacity.is_finite() || layer.opacity <= 0.0 {
                continue;
            }
            composite_layer_cached(&mut main, canvas_w, canvas_h, layer, cache)?;
        }
        premultiplied_to_image(&main, canvas_w, canvas_h)
    }

    pub(super) fn group_composite_cached(
        &self,
        members: &[&CompositeLayer],
        canvas_w: u32,
        canvas_h: u32,
        cache: &mut CompositeCache,
    ) -> Result<RgbaImage, MediaError> {
        let mut key = 0xcbf2_9ce4_8422_2325u64;
        mix_u32(&mut key, canvas_w);
        mix_u32(&mut key, canvas_h);
        mix_u32(&mut key, members.len() as u32);
        for member in members {
            let digest = member.render_digest();
            mix_u32(&mut key, (digest & 0xffff_ffff) as u32);
            mix_u32(&mut key, (digest >> 32) as u32);
        }
        if let Some(image) = cache.groups.get(&key) {
            cache.stats.group_hits += 1;
            return Ok(image.clone());
        }
        cache.stats.group_misses += 1;
        let count = (canvas_w as usize) * (canvas_h as usize);
        let mut isolated = vec![[0.0f32; 4]; count];
        for member in members {
            if !member.visible || !member.opacity.is_finite() || member.opacity <= 0.0 {
                continue;
            }
            composite_layer_cached(&mut isolated, canvas_w, canvas_h, member, cache)?;
        }
        let image = premultiplied_to_image(&isolated, canvas_w, canvas_h)?;
        if cache.groups.len() >= MAX_GROUP_CACHE {
            cache.groups.clear();
        }
        cache.groups.insert(key, image.clone());
        Ok(image)
    }
}
