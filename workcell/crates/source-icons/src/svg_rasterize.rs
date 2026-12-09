use filtra::types::{Primitive, Rect};
use filtra::{Plan, Transform as FilterTransform};
use image::{DynamicImage, RgbaImage};
use resvg::tiny_skia::{IntRect, Pixmap, Transform};
use resvg::usvg::filter::Filter;
use resvg::usvg::{
    ClipPath, Group, ImageHrefResolver, Mask, Node, Options, Paint, Resolvers, Tree,
};
use thiserror::Error;

const MAX_DIMENSION: u32 = 4_096;
const MAX_PIXELS: u64 = 4_096 * 4_096;
const MAX_TOTAL_PIXMAP_BYTES: u64 = 64 * 1024 * 1024;
const MAX_TREE_NODES: usize = 10_000;
const MAX_TREE_DEPTH: usize = 64;
const MAX_LAYER_DIMENSION_MULTIPLIER: u32 = 5;
const MAX_LAYER_ORIGIN_MULTIPLIER: i32 = -2;
// Masks and clips can retain multiple layer-sized buffers.
const MASK_CLIP_BUFFERS: u64 = 3;
// filtra's morphology kernel allocates one layer-sized buffer beside its planned buffers.
const FILTER_SCRATCH_BUFFERS: u64 = 1;
// Row buffers of filtra's kernels, in layer-wide pixel rows. The blur ring, the largest,
// needs about 26, because blurs are decimated until a small kernel is left.
const FILTER_SCRATCH_ROWS: u64 = 32;
// filtra's convolution caches each kernel row as four `f32` channel planes.
const CONVOLVE_PIXEL_ROWS_PER_KERNEL_ROW: u64 = 4;
const CONVOLVE_ROW_PADDING: u64 = 8;
// Weights and plan bookkeeping that do not grow with the layer.
const FILTER_FIXED_SCRATCH_PIXELS: u64 = 4_096;
const MAX_TURBULENCE_OCTAVES: i32 = 10;
const LAYER_ANTIALIAS_PADDING: i32 = 2;

/// A parsed SVG whose resource and allocation behavior is fixed by this module.
pub(crate) struct SafeSvg {
    tree: Tree,
    width: f32,
    height: f32,
}

#[derive(Debug, Error)]
pub(crate) enum SvgRasterizeError {
    #[error("SVG contains a disallowed document type declaration")]
    DocumentType,
    #[error("SVG parsing failed: {0}")]
    Parse(#[from] resvg::usvg::Error),
    #[error("SVG dimensions exceed the decode limit")]
    Dimensions,
    #[error("SVG tree exceeds the complexity limit")]
    Complexity,
    #[error("SVG uses a feature outside the bounded rendering profile: {0}")]
    UnsupportedFeature(&'static str),
    #[error("SVG pixmap would exceed the allocation limit")]
    Allocation,
}

impl SafeSvg {
    pub(crate) fn parse(bytes: &[u8]) -> Result<Self, SvgRasterizeError> {
        // usvg never performs network I/O, but it permits DTD parsing. Favicons
        // need no entities, so reject DTDs before XML parsing to remove entity
        // expansion and external-identifier ambiguity from this trust boundary.
        if contains_ascii_case_insensitive(bytes, b"<!doctype") {
            return Err(SvgRasterizeError::DocumentType);
        }

        let tree = Tree::from_data(bytes, &isolated_options(), &isolated_resolvers())?;
        let width = tree.size().width();
        let height = tree.size().height();
        validate_intrinsic_dimensions(width, height)?;
        // Pattern tile pixmaps are sized independently from the output canvas.
        // Reject them rather than trying to infer a safe bound through arbitrary
        // pattern transforms. Solid colors and gradients remain supported.
        if !tree.patterns().is_empty() {
            return Err(SvgRasterizeError::UnsupportedFeature("pattern paint"));
        }
        analyze_tree(tree.root(), None)?;
        Ok(Self {
            tree,
            width,
            height,
        })
    }

    pub(crate) fn rasterize(&self, requested_size: u32) -> Result<DynamicImage, SvgRasterizeError> {
        let requested_size = requested_size.max(1);
        let scale = (requested_size as f32 / self.width)
            .min(requested_size as f32 / self.height)
            .min(1.0);
        let width = scaled_dimension(self.width, scale, requested_size);
        let height = scaled_dimension(self.height, scale, requested_size);
        let context = RenderContext::new(width, height, scale)?;
        let stats = analyze_tree(self.tree.root(), Some(&context))?;
        validate_pixmap_budget(width, height, stats.max_allocation_pixels)?;

        // The only raster target is this bounded in-memory pixmap. resvg's
        // intermediate layers are bounded relative to it, and the budget above
        // accounts for the deepest simultaneously isolated group stack.
        let mut pixmap = Pixmap::new(width, height).ok_or(SvgRasterizeError::Allocation)?;
        resvg::render(
            &self.tree,
            Transform::from_scale(scale, scale),
            &mut pixmap.as_mut(),
        );
        let pixels = pixmap.take_demultiplied();
        let image =
            RgbaImage::from_raw(width, height, pixels).ok_or(SvgRasterizeError::Allocation)?;
        Ok(DynamicImage::ImageRgba8(image))
    }
}

pub(crate) fn isolated_options() -> Options {
    Options {
        resources_dir: None,
        style_sheet: None,
        ..Options::default()
    }
}

pub(crate) fn isolated_resolvers() -> Resolvers<'static> {
    // resvg is compiled without text, system-font, memmap-font, or raster-image
    // features. These resolvers additionally deny data URLs and every string
    // href, so parsing cannot read files or delegate nested image allocation.
    Resolvers {
        image_href: ImageHrefResolver {
            resolve_data: Box::new(|_, _, _, _| None),
            resolve_string: Box::new(|_, _, _| None),
        },
    }
}

fn validate_intrinsic_dimensions(width: f32, height: f32) -> Result<(), SvgRasterizeError> {
    if !width.is_finite() || !height.is_finite() || width <= 0.0 || height <= 0.0 {
        return Err(SvgRasterizeError::Dimensions);
    }
    let width = width.ceil() as u64;
    let height = height.ceil() as u64;
    if width > u64::from(MAX_DIMENSION)
        || height > u64::from(MAX_DIMENSION)
        || width.saturating_mul(height) > MAX_PIXELS
    {
        Err(SvgRasterizeError::Dimensions)
    } else {
        Ok(())
    }
}

fn scaled_dimension(value: f32, scale: f32, requested_size: u32) -> u32 {
    (value * scale).ceil().clamp(1.0, requested_size as f32) as u32
}

fn validate_pixmap_budget(
    width: u32,
    height: u32,
    allocation_pixels: u64,
) -> Result<(), SvgRasterizeError> {
    let pixels = u64::from(width).saturating_mul(u64::from(height));
    let bytes = pixels.saturating_add(allocation_pixels).saturating_mul(4);
    if pixels > MAX_PIXELS || bytes > MAX_TOTAL_PIXMAP_BYTES {
        Err(SvgRasterizeError::Allocation)
    } else {
        Ok(())
    }
}

/// Mirrors the bounds resvg's `render::Context` and `render_layer` give each layer.
struct RenderContext {
    transform: Transform,
    max_bbox: IntRect,
    /// The layer's own pixmap, which is also the part of it that reaches the output.
    needed_bbox: IntRect,
}

impl RenderContext {
    fn new(width: u32, height: u32, scale: f32) -> Result<Self, SvgRasterizeError> {
        let max_bbox = IntRect::from_xywh(
            (width as i32) * MAX_LAYER_ORIGIN_MULTIPLIER,
            (height as i32) * MAX_LAYER_ORIGIN_MULTIPLIER,
            width * MAX_LAYER_DIMENSION_MULTIPLIER,
            height * MAX_LAYER_DIMENSION_MULTIPLIER,
        )
        .ok_or(SvgRasterizeError::Allocation)?;
        Ok(Self {
            transform: Transform::from_scale(scale, scale),
            max_bbox,
            needed_bbox: pixmap_rect(width, height)?,
        })
    }

    fn for_group(&self, group: &Group) -> Result<Option<Self>, SvgRasterizeError> {
        let transform = self.transform.pre_concat(group.transform());
        if !group.should_isolate() {
            return Ok(Some(Self { transform, ..*self }));
        }
        let filtered = !group.filters().is_empty();
        let inverse = if filtered {
            let sx = transform.sx.hypot(transform.ky);
            let sy = transform.kx.hypot(transform.sy);
            Transform::from_row(
                transform.sx / sx,
                transform.ky / sx,
                transform.kx / sy,
                transform.sy / sy,
                0.0,
                0.0,
            )
            .invert()
            .ok_or(SvgRasterizeError::Allocation)?
        } else {
            Transform::identity()
        };
        let max_bbox = transform_bbox(self.max_bbox, inverse)?;
        let needed_bbox = transform_bbox(self.needed_bbox, inverse)?;
        let transform = inverse.pre_concat(transform);
        let Some(bbox) = group.layer_bounding_box() else {
            return Ok(None);
        };
        let bbox = bbox
            .transform(transform)
            .ok_or(SvgRasterizeError::Allocation)?;
        let ibbox = if filtered {
            IntRect::from_xywh(
                bbox.x().floor() as i32,
                bbox.y().floor() as i32,
                bbox.width().ceil().max(1.0) as u32,
                bbox.height().ceil().max(1.0) as u32,
            )
            .ok_or(SvgRasterizeError::Allocation)?
            .intersect(&max_bbox)
        } else {
            IntRect::from_xywh(
                (bbox.x().floor() as i32)
                    .checked_sub(LAYER_ANTIALIAS_PADDING)
                    .ok_or(SvgRasterizeError::Allocation)?,
                (bbox.y().floor() as i32)
                    .checked_sub(LAYER_ANTIALIAS_PADDING)
                    .ok_or(SvgRasterizeError::Allocation)?,
                (bbox.width().ceil() as u32)
                    .checked_add((LAYER_ANTIALIAS_PADDING * 2) as u32)
                    .ok_or(SvgRasterizeError::Allocation)?,
                (bbox.height().ceil() as u32)
                    .checked_add((LAYER_ANTIALIAS_PADDING * 2) as u32)
                    .ok_or(SvgRasterizeError::Allocation)?,
            )
            .ok_or(SvgRasterizeError::Allocation)?
            .intersect(&needed_bbox)
        };
        let Some(ibbox) = ibbox else {
            return Ok(None);
        };
        let dx = bbox.x() - (bbox.x() - ibbox.x() as f32);
        let dy = bbox.y() - (bbox.y() - ibbox.y() as f32);
        Ok(Some(Self {
            transform: Transform::from_translate(-dx, -dy).pre_concat(transform),
            max_bbox: max_bbox
                .translate(-ibbox.x(), -ibbox.y())
                .ok_or(SvgRasterizeError::Allocation)?,
            needed_bbox: pixmap_rect(ibbox.width(), ibbox.height())?,
        }))
    }

    fn filter_plan<'a>(&self, filter: &'a Filter) -> Plan<'a, Group> {
        let (sx, sy) = self.transform.get_scale();
        Plan::new(
            filter,
            FilterTransform::new(sx, sy, self.transform.tx, self.transform.ty),
            self.needed_bbox.width(),
            self.needed_bbox.height(),
        )
    }

    /// resvg renders an `feImage` into its result buffer, placed at the primitive subregion.
    /// That buffer lies within this layer, so treating it as the whole layer bounds every
    /// layer the image content isolates and culls none of it that resvg would draw.
    fn for_filter_image(&self, subregion: Rect) -> Self {
        let (sx, sy) = self.transform.get_scale();
        Self {
            transform: Transform::from_row(
                sx,
                0.0,
                0.0,
                sy,
                subregion.x * sx + self.transform.tx,
                subregion.y * sy + self.transform.ty,
            ),
            max_bbox: self.needed_bbox,
            needed_bbox: self.needed_bbox,
        }
    }

    fn pixels(&self) -> u64 {
        u64::from(self.max_bbox.width()) * u64::from(self.max_bbox.height())
    }
}

fn pixmap_rect(width: u32, height: u32) -> Result<IntRect, SvgRasterizeError> {
    IntRect::from_xywh(0, 0, width, height).ok_or(SvgRasterizeError::Allocation)
}

fn transform_bbox(rect: IntRect, transform: Transform) -> Result<IntRect, SvgRasterizeError> {
    rect.to_rect()
        .transform(transform)
        .and_then(|rect| rect.round_out())
        .ok_or(SvgRasterizeError::Allocation)
}

#[derive(Default)]
struct TreeStats {
    nodes: usize,
    max_allocation_pixels: u64,
}

impl TreeStats {
    fn record(&mut self, depth: usize, allocation_pixels: u64) -> Result<(), SvgRasterizeError> {
        self.nodes = self.nodes.saturating_add(1);
        if depth > MAX_TREE_DEPTH || self.nodes > MAX_TREE_NODES {
            return Err(SvgRasterizeError::Complexity);
        }
        if allocation_pixels.saturating_mul(4) > MAX_TOTAL_PIXMAP_BYTES {
            return Err(SvgRasterizeError::Allocation);
        }
        self.max_allocation_pixels = self.max_allocation_pixels.max(allocation_pixels);
        Ok(())
    }
}

fn analyze_tree(
    root: &Group,
    context: Option<&RenderContext>,
) -> Result<TreeStats, SvgRasterizeError> {
    let mut stats = TreeStats::default();
    analyze_group(root, 0, 0, context, &mut stats)?;
    Ok(stats)
}

fn analyze_group(
    group: &Group,
    depth: usize,
    allocation_pixels: u64,
    context: Option<&RenderContext>,
    stats: &mut TreeStats,
) -> Result<(), SvgRasterizeError> {
    stats.record(depth, allocation_pixels)?;
    for node in group.children() {
        match node {
            Node::Group(group) => {
                analyze_render_group(group, depth + 1, allocation_pixels, context, stats)?;
            }
            Node::Text(text) => {
                analyze_render_group(
                    text.flattened(),
                    depth + 1,
                    allocation_pixels,
                    context,
                    stats,
                )?;
            }
            Node::Path(path) => {
                stats.record(depth + 1, allocation_pixels)?;
                if matches!(
                    path.fill().map(|fill| fill.paint()),
                    Some(Paint::Pattern(_))
                ) || matches!(
                    path.stroke().map(|stroke| stroke.paint()),
                    Some(Paint::Pattern(_))
                ) {
                    return Err(SvgRasterizeError::UnsupportedFeature("pattern paint"));
                }
            }
            Node::Image(_) => {
                return Err(SvgRasterizeError::UnsupportedFeature("image"));
            }
        }
    }
    Ok(())
}

fn analyze_render_group(
    group: &Group,
    depth: usize,
    allocation_pixels: u64,
    context: Option<&RenderContext>,
    stats: &mut TreeStats,
) -> Result<(), SvgRasterizeError> {
    let transformed_context = context
        .map(|context| context.for_group(group))
        .transpose()?
        .flatten();
    if context.is_some() && transformed_context.is_none() {
        return Ok(());
    }
    let context = transformed_context.as_ref();
    let pixels = context.map_or(0, RenderContext::pixels);
    let layers =
        allocation_pixels.saturating_add(pixels.saturating_mul(u64::from(group.should_isolate())));
    analyze_group(group, depth, layers, context, stats)?;

    if let Some(clip) = group.clip_path() {
        analyze_clip(clip, depth + 1, layers, context, stats)?;
    }
    if let Some(mask) = group.mask() {
        analyze_mask(mask, depth + 1, layers, context, stats)?;
    }
    for filter in group.filters() {
        let filter_layers = context.map_or(layers, |context| {
            let plan = context.filter_plan(filter);
            let buffers = u64::try_from(plan.buffer_count())
                .unwrap_or(u64::MAX)
                .saturating_mul(plan.buffer_size());
            layers
                .saturating_add(buffers)
                .saturating_add(pixels.saturating_mul(FILTER_SCRATCH_BUFFERS))
                .saturating_add(filter_row_scratch(filter, context.max_bbox.width()))
        });
        for (node, subregion) in filter.nodes().iter().zip(filter.subregions()) {
            stats.record(depth + 1, filter_layers)?;
            match &node.primitive {
                Primitive::Turbulence(turbulence)
                    if turbulence.num_octaves > MAX_TURBULENCE_OCTAVES =>
                {
                    return Err(SvgRasterizeError::Complexity);
                }
                Primitive::Image(root) => {
                    let image_context = context.map(|context| context.for_filter_image(subregion));
                    analyze_group(
                        root,
                        depth + 1,
                        filter_layers,
                        image_context.as_ref(),
                        stats,
                    )?;
                }
                _ => {}
            }
        }
    }
    Ok(())
}

fn filter_row_scratch(filter: &Filter, layer_width: u32) -> u64 {
    let layer_width = u64::from(layer_width);
    filter
        .nodes()
        .iter()
        .map(|node| match &node.primitive {
            Primitive::ConvolveMatrix(convolve) => u64::from(convolve.order_y)
                .saturating_mul(CONVOLVE_PIXEL_ROWS_PER_KERNEL_ROW)
                .saturating_mul(
                    layer_width
                        .saturating_add(u64::from(convolve.order_x))
                        .saturating_add(CONVOLVE_ROW_PADDING),
                )
                .saturating_add(u64::try_from(convolve.kernel.len()).unwrap_or(u64::MAX)),
            _ => 0,
        })
        .fold(FILTER_SCRATCH_ROWS.saturating_mul(layer_width), u64::max)
        .saturating_add(FILTER_FIXED_SCRATCH_PIXELS)
}

fn analyze_clip(
    clip: &ClipPath,
    depth: usize,
    allocation_pixels: u64,
    context: Option<&RenderContext>,
    stats: &mut TreeStats,
) -> Result<(), SvgRasterizeError> {
    let layers = allocation_pixels.saturating_add(
        context
            .map_or(0, RenderContext::pixels)
            .saturating_mul(MASK_CLIP_BUFFERS),
    );
    if let Some(context) = context {
        analyze_clip_group(clip.root(), depth, layers, context, stats)?;
    } else {
        analyze_group(clip.root(), depth, layers, None, stats)?;
    }
    if let Some(linked) = clip.clip_path() {
        analyze_clip(linked, depth + 1, layers, context, stats)?;
    }
    Ok(())
}

fn analyze_clip_group(
    group: &Group,
    depth: usize,
    allocation_pixels: u64,
    context: &RenderContext,
    stats: &mut TreeStats,
) -> Result<(), SvgRasterizeError> {
    stats.record(depth, allocation_pixels)?;
    for node in group.children() {
        match node {
            Node::Group(group) => {
                let layers = allocation_pixels.saturating_add(
                    context
                        .pixels()
                        .saturating_mul(u64::from(group.clip_path().is_some())),
                );
                analyze_clip_group(group, depth + 1, layers, context, stats)?;
                if let Some(clip) = group.clip_path() {
                    analyze_clip(clip, depth + 1, layers, Some(context), stats)?;
                }
            }
            Node::Text(text) => {
                analyze_clip_group(
                    text.flattened(),
                    depth + 1,
                    allocation_pixels,
                    context,
                    stats,
                )?;
            }
            Node::Path(_) | Node::Image(_) => stats.record(depth + 1, allocation_pixels)?,
        }
    }
    Ok(())
}

fn analyze_mask(
    mask: &Mask,
    depth: usize,
    allocation_pixels: u64,
    context: Option<&RenderContext>,
    stats: &mut TreeStats,
) -> Result<(), SvgRasterizeError> {
    let layers = allocation_pixels.saturating_add(
        context
            .map_or(0, RenderContext::pixels)
            .saturating_mul(MASK_CLIP_BUFFERS),
    );
    analyze_group(mask.root(), depth, layers, context, stats)?;
    if let Some(linked) = mask.mask() {
        analyze_mask(linked, depth + 1, layers, context, stats)?;
    }
    Ok(())
}

fn contains_ascii_case_insensitive(haystack: &[u8], needle: &[u8]) -> bool {
    haystack
        .windows(needle.len())
        .any(|window| window.eq_ignore_ascii_case(needle))
}
