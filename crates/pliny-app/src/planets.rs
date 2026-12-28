use std::{collections::HashMap, sync::Arc};

use gpui::{
    App, Bounds, Canvas, ContentMask, Corners, Global, Pixels, RenderImage, Styled as _, Window,
    canvas, point, px, size,
};
use image::{Frame, RgbaImage};
use pliny_theme::{
    Color, Planet, Shade,
    planets::{self, Drawing, HORIZON_HEIGHT, ICON_SIZE},
};

use crate::bars::WindowTokens;

/// The pictures that were drawn before, so that each is worked out only once.
#[derive(Default)]
pub(crate) struct Pictures {
    pub icons: HashMap<Look, Arc<RenderImage>>,
    /// Only the last one, because it's large and only one shows at a time.
    pub horizon: Option<(Look, Arc<RenderImage>)>,
}

impl Global for Pictures {}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct Look {
    planet: Planet,
    shade: Shade,
    /// How many pixels of the drawing are in a row.
    width: usize,
    /// How many of the screen's pixels each of those covers, across and down.
    scale: usize,
}

/// A square with the planet's picture. It means nothing to a screen reader, so what it's in needs a
/// name.
pub(crate) fn icon(planet: Planet, tokens: &WindowTokens) -> Canvas<()> {
    let (shade, pixel) = (tokens.shade, tokens.planet_pixel);
    canvas(
        |_, _, _| (),
        move |bounds, (), window, cx| {
            let look = Look {
                planet,
                shade,
                width: ICON_SIZE,
                scale: scale_for(pixel, window),
            };
            if let Some(picture) = icon_picture(look, cx) {
                let side = length(look.width, look, window);
                let corner = window.pixel_snap_point(bounds.origin);
                paint(picture, Bounds::new(corner, size(side, side)), window);
            }
        },
    )
    .flex_none()
    .size(tokens.planet_size)
}

fn icon_picture(look: Look, cx: &mut App) -> Option<Arc<RenderImage>> {
    let drawn = cx.try_global::<Pictures>();
    if let Some(picture) = drawn.and_then(|pictures| pictures.icons.get(&look)) {
        return Some(picture.clone());
    }
    let picture = render(&planets::icon(look.planet, look.shade), look.scale)?;
    let pictures = cx.default_global::<Pictures>();
    pictures.icons.insert(look, picture.clone());
    Some(picture)
}

/// The top of the planet, as wide as what it's in. It ends at the bottom of its space.
pub(crate) fn horizon(tokens: &WindowTokens) -> Canvas<()> {
    let (planet, shade, pixel) = (tokens.planet, tokens.shade, tokens.horizon_pixel);
    canvas(
        |_, _, _| (),
        move |bounds, (), window, cx| {
            let look = Look {
                planet,
                shade,
                width: (bounds.size.width / pixel).ceil() as usize,
                scale: scale_for(pixel, window),
            };
            if let Some(picture) = horizon_picture(look, cx) {
                let size = size(
                    length(look.width, look, window),
                    length(HORIZON_HEIGHT, look, window),
                );
                let corner = window.pixel_snap_point(bounds.bottom_left());
                let place = Bounds::new(point(corner.x, corner.y - size.height), size);
                window.with_content_mask(Some(ContentMask { bounds }), |window| {
                    paint(picture, place, window);
                });
            }
        },
    )
    .flex_none()
    .w_full()
    .h(tokens.horizon_height)
}

fn horizon_picture(look: Look, cx: &mut App) -> Option<Arc<RenderImage>> {
    let drawn = cx.try_global::<Pictures>();
    if let Some((last, picture)) = drawn.and_then(|pictures| pictures.horizon.as_ref())
        && *last == look
    {
        return Some(picture.clone());
    }
    let drawing = planets::horizon(look.planet, look.shade, look.width);
    let picture = render(&drawing, look.scale)?;
    cx.default_global::<Pictures>().horizon = Some((look, picture.clone()));
    Some(picture)
}

fn scale_for(pixel: Pixels, window: &Window) -> usize {
    (pixel.as_f32() * window.scale_factor()).round().max(1.) as usize
}

/// How large a picture is in the window, so that it has the screen's own pixels.
fn length(pixels: usize, look: Look, window: &Window) -> Pixels {
    px((pixels * look.scale) as f32 / window.scale_factor())
}

/// Draws every pixel as a square of the screen's own, because GPUI blurs a picture that it has to
/// stretch.
fn render(drawing: &Drawing, scale: usize) -> Option<Arc<RenderImage>> {
    let length = |pixels: usize| u32::try_from(pixels.checked_mul(scale)?).ok();
    let (width, height) = (length(drawing.width())?, length(drawing.height())?);
    let mut bytes = Vec::with_capacity(width as usize * height as usize * 4);
    for y in 0..height as usize {
        for x in 0..width as usize {
            // GPUI has blue first.
            let pixel = drawing.at(x / scale, y / scale).map_or([0; 4], |color| {
                let Color(color) = color;
                let [_, red, green, blue] = color.to_be_bytes();
                [blue, green, red, u8::MAX]
            });
            bytes.extend(pixel);
        }
    }
    let image = RgbaImage::from_raw(width, height, bytes)?;
    Some(Arc::new(RenderImage::new(vec![Frame::new(image)])))
}

fn paint(picture: Arc<RenderImage>, place: Bounds<Pixels>, window: &mut Window) {
    let painted = window.paint_image(place, place, Corners::default(), picture, 0, false);
    if let Err(error) = painted {
        eprintln!("A planet can't be drawn: {error:#}");
    }
}
