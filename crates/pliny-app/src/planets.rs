use std::{collections::HashMap, sync::Arc, time::Duration};

use gpui::{
    App, AppContext as _, Bounds, Canvas, ContentMask, Context, Corners, Global,
    InteractiveElement as _, IntoElement, MouseButton, ParentElement as _, Pixels, Render,
    RenderImage, Styled as _, Task, Window, canvas, div, point, px, size,
};
use image::{Frame, RgbaImage};
use pliny_theme::{
    Color, Planet, Shade,
    planets::{self, Drawing, HORIZON_HEIGHT, ICON_SIZE},
};

use crate::{bars::WindowTokens, controls::keep_focus, open_draft::log};

/// The icons that were drawn before, so that each is worked out only once.
#[derive(Default)]
pub(crate) struct Pictures {
    pub icons: HashMap<Look, Arc<RenderImage>>,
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

/// The top of the chosen planet, at the foot of the sidebar. It's a view of its own, so that the rows
/// above it aren't drawn again when it turns.
pub(crate) struct Horizon {
    tokens: WindowTokens,
    /// How much of a turn it has made.
    turned: Duration,
    /// What it looks like now. There's none until it's drawn for the first time.
    picture: Option<(Look, Arc<RenderImage>)>,
    /// Nothing while it stands still, so that no timer wakes Pliny.
    turning: Option<Task<()>>,
}

impl Horizon {
    pub fn new(tokens: WindowTokens) -> Self {
        Self {
            tokens,
            turned: Duration::ZERO,
            picture: None,
            turning: None,
        }
    }

    pub fn set_tokens(&mut self, tokens: WindowTokens, cx: &mut Context<Self>) {
        self.tokens = tokens;
        cx.notify();
    }

    /// Goes on from where it stopped.
    pub fn set_turning(&mut self, is_turning: bool, cx: &mut Context<Self>) {
        if !is_turning {
            self.turning = None;
            return;
        }
        if self.turning.is_some() {
            return;
        }
        let step = self.tokens.horizon_step;
        self.turning = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(step).await;
                let drawing = match this.update(cx, |this, cx| this.draw_next(cx)) {
                    Ok(drawing) => drawing,
                    Err(error) => return log(Err(error)),
                };
                let Some(drawing) = drawing else {
                    continue;
                };
                let next = drawing.await;
                let shown = this.update(cx, |this, cx| this.show_next(next, cx));
                if shown.is_err() {
                    return log(shown);
                }
            }
        }));
    }

    /// Works out the next picture away from the thread that draws the window.
    fn draw_next(&self, cx: &App) -> Option<Task<Next>> {
        let (look, last) = self.picture.clone()?;
        let turn = self.tokens.horizon_turn;
        let turned = self.turned + self.tokens.horizon_step;
        let turned = turned.checked_sub(turn).unwrap_or(turned);
        Some(cx.background_spawn(async move {
            let picture = horizon_picture(look, turned, turn);
            Next {
                look,
                turned,
                picture: picture.filter(|picture| picture.as_bytes(0) != last.as_bytes(0)),
            }
        }))
    }

    fn show_next(&mut self, next: Next, cx: &mut Context<Self>) {
        let Some((_, picture)) = self.picture.as_mut().filter(|(look, _)| *look == next.look)
        else {
            return;
        };
        self.turned = next.turned;
        if let Some(next) = next.picture {
            *picture = next;
            cx.notify();
        }
    }

    fn picture(&mut self, look: Look) -> Option<Arc<RenderImage>> {
        if let Some((last, picture)) = &self.picture
            && *last == look
        {
            return Some(picture.clone());
        }
        let picture = horizon_picture(look, self.turned, self.tokens.horizon_turn)?;
        self.picture = Some((look, picture.clone()));
        Some(picture)
    }

    #[cfg(test)]
    pub fn turned(&self) -> Duration {
        self.turned
    }

    #[cfg(test)]
    pub fn last_picture(&self) -> Option<&Arc<RenderImage>> {
        self.picture.as_ref().map(|(_, picture)| picture)
    }
}

/// What the horizon looks like one step further.
struct Next {
    look: Look,
    turned: Duration,
    /// Nothing if no pixel changes.
    picture: Option<Arc<RenderImage>>,
}

impl Render for Horizon {
    /// The picture is as wide as the sidebar and ends at the bottom of its space.
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let tokens = &self.tokens;
        let (planet, shade, pixel) = (tokens.planet, tokens.shade, tokens.horizon_pixel);
        let this = cx.entity();
        let picture = canvas(
            |_, _, _| (),
            move |bounds, (), window, cx| {
                let look = Look {
                    planet,
                    shade,
                    width: (bounds.size.width / pixel).ceil() as usize,
                    scale: scale_for(pixel, window),
                };
                if let Some(picture) = this.update(cx, |this, _| this.picture(look)) {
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
        );
        div()
            .flex_none()
            .w_full()
            .h(tokens.horizon_height)
            .bg(tokens.surface)
            .border_r(tokens.line_width)
            .border_color(tokens.line)
            .on_mouse_down(MouseButton::Left, keep_focus)
            .child(picture.size_full())
    }
}

fn horizon_picture(look: Look, turned: Duration, turn: Duration) -> Option<Arc<RenderImage>> {
    let degrees = turned.div_duration_f64(turn) * 360.;
    let drawing = planets::horizon(look.planet, look.shade, look.width, degrees);
    render(&drawing, look.scale)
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
