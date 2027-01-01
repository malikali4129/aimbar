//! What makes the bar feel alive: coming out from under the pointer, icons that give way and hop,
//! light spreading from a click. All of it runs in the compositor. Sizes are physical pixels.
use crate::glass::{fade, fade_late, go, go_at, scale, single, span, ui_color, Glass};
use crate::{Bitmap, Gfx, Painter};
use smooth_motion::Spring;
use smooth_shapes::color::Color;
use smooth_shapes::Rect;
use std::cell::Cell;
use std::rc::Rc;
use std::time::{Duration, Instant};
use windows::core::*;
use windows::UI::Composition::*;
use windows_numerics::{Vector2, Vector3};

/// How far something is from its place, and how large.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Away {
    pub x: f32,
    pub y: f32,
    pub scale: f32,
}

/// Takes a piece of glass over the edge of the screen and back. What the glass does by itself
/// happens inside, so neither has to know about the other.
pub struct Carrier {
    pub visual: ContainerVisual,
    /// From when on nothing of it can be seen.
    gone: Cell<Option<Instant>>,
}

impl Carrier {
    pub fn new(gfx: &Gfx, glass: &Glass) -> Result<Carrier> {
        let visual = gfx.compositor.CreateContainerVisual()?;
        visual.Children()?.InsertAtTop(&glass.root)?;
        glass.rest(&visual.cast()?)?;
        Ok(Carrier { visual, gone: Cell::new(None) })
    }
    /// Out of sight, at once.
    pub fn stow(&self) -> Result<()> {
        self.gone.set(Some(Instant::now()));
        fade(&self.visual, None, 0.0, Duration::ZERO, Duration::ZERO)
    }
    /// Liquid-bloom in from `from` after `after`, staying hidden until the animation begins.
    pub fn bloom_in(&self, from: Away, on: Option<Spring>, after: Duration, time: Duration) -> Result<()> {
        self.gone.set(None);
        go(&self.visual, h!("Offset.X"), Some(from.x), 0.0, on, after)?;
        go(&self.visual, h!("Offset.Y"), Some(from.y), 0.0, on, after)?;
        scale(&self.visual, Some(from.scale), 1.0, on, after)?;
        fade(&self.visual, Some(0.0), 1.0, time, after)
    }
    /// Come from there to where it belongs. If it has not quite left yet, it just turns around.
    pub fn enter(&self, from: Away, on: Option<Spring>, after: Duration, time: Duration) -> Result<()> {
        let hidden = self.gone.take().is_some_and(|t| Instant::now() >= t);
        let start = |v| hidden.then_some(v);
        let after = if hidden { after } else { Duration::ZERO };
        go(&self.visual, h!("Offset.X"), start(from.x), 0.0, on, after)?;
        go(&self.visual, h!("Offset.Y"), start(from.y), 0.0, on, after)?;
        scale(&self.visual, start(from.scale), 1.0, on, after)?;
        fade(&self.visual, start(0.0), 1.0, time, after)
    }
    /// Go there and disappear. `run_up`: see `Motion`.
    pub fn leave(&self, to: Away, on: Option<Spring>, after: Duration, time: Duration, run_up: Option<f32>) -> Result<()> {
        self.gone.set(Some(Instant::now() + after + time));
        let back = |way: f32| run_up.map(|r| -way * r);
        go_at(&self.visual, h!("Offset.X"), None, to.x, on, after, back(to.x))?;
        go_at(&self.visual, h!("Offset.Y"), None, to.y, on, after, back(to.y))?;
        scale(&self.visual, None, to.scale, on, after)?;
        fade_late(&self.visual, 0.0, time, after)
    }
}

/// Leave the ground and land again, squashed a little on both occasions. `to`: how far it gets, in one of the four
/// directions. The centre point of the visual is where it stands.
pub fn hop(v: &Visual, to: (f32, f32), time: Duration) -> Result<()> {
    if time.is_zero() {
        return Ok(());
    }
    let c = v.Compositor()?;
    let rise = c.CreateCubicBezierEasingFunction(Vector2 { X: 0.2, Y: 0.75 }, Vector2 { X: 0.45, Y: 1.0 })?;
    let fall = c.CreateCubicBezierEasingFunction(Vector2 { X: 0.55, Y: 0.0 }, Vector2 { X: 0.8, Y: 0.25 })?;
    let move_through = |name: &HSTRING, keys: &[(f32, f32, &CubicBezierEasingFunction)]| -> Result<()> {
        let a = c.CreateScalarKeyFrameAnimation()?;
        for (t, x, e) in keys {
            a.InsertKeyFrameWithEasingFunction(*t, *x, *e)?;
        }
        a.SetDuration(span(time))?;
        v.StartAnimation(name, &a)
    };
    let (way, to, wide, high) = if to.0 != 0.0 { (h!("Offset.X"), to.0, h!("Scale.Y"), h!("Scale.X")) } else { (h!("Offset.Y"), to.1, h!("Scale.X"), h!("Scale.Y")) };
    move_through(way, &[(0.08, 0.0, &fall), (0.36, to, &rise), (0.64, 0.0, &fall), (0.80, to * 0.16, &rise), (1.0, 0.0, &fall)])?;
    move_through(wide, &[(0.08, 1.08, &fall), (0.24, 0.95, &rise), (0.60, 0.98, &fall), (0.70, 1.10, &rise), (1.0, 1.0, &rise)])?;
    move_through(high, &[(0.08, 0.88, &fall), (0.24, 1.07, &rise), (0.60, 1.02, &fall), (0.70, 0.88, &rise), (1.0, 1.0, &rise)])
}
/// Sink by about so many pixels, in one of the four directions, and come back up: what it stands for went away.
pub fn dip(v: &Visual, to: (f32, f32), on: Option<Spring>) -> Result<()> {
    let Some(s) = on else { return Ok(()) };
    let (way, down) = if to.0 != 0.0 { (h!("Offset.X"), to.0) } else { (h!("Offset.Y"), to.1) };
    let a = v.Compositor()?.CreateSpringScalarAnimation()?;
    a.SetDampingRatio(s.zeta)?;
    a.SetPeriod(span(s.period()))?;
    a.SetFinalValue(&single(0.0)?)?;
    a.SetInitialVelocity(down * s.omega * 1.7)?;
    v.StartAnimation(way, &a)?;
    scale(v, None, 1.0, on, Duration::ZERO)
}

/// Round light, fading towards its rim.
fn light(c: &Compositor, col: Color) -> Result<CompositionRadialGradientBrush> {
    let b = c.CreateRadialGradientBrush()?;
    for (at, k) in [(0.0, 1.0), (0.35, 0.62), (0.7, 0.18), (1.0, 0.0)] {
        b.ColorStops()?.Append(&c.CreateColorGradientStopWithOffsetAndColor(at, ui_color(col.alpha(col.a * k)))?)?;
    }
    Ok(b)
}

/// Something in the air above everything else, with its shadow. `w` and `h` as they are on the screen.
fn afloat(gfx: &Rc<Gfx>, w: f32, h: f32, k: f32, draw: impl Fn(&mut Painter)) -> Result<ContainerVisual> {
    let c = &gfx.compositor;
    let l = gfx.layer()?;
    l.paint(w / k, h / k, k, draw)?;
    let shadow = c.CreateDropShadow()?;
    shadow.SetMask(l.brush())?;
    shadow.SetBlurRadius(26.0 * k)?;
    shadow.SetOffset(Vector3 { X: 0.0, Y: 8.0 * k, Z: 0.0 })?;
    shadow.SetOpacity(0.45)?;
    l.visual.SetShadow(&shadow)?;
    let v = c.CreateContainerVisual()?;
    v.Children()?.InsertAtTop(&l.visual)?;
    Ok(v)
}

/// What hangs on the pointer while it is dragged. It leans back from the way it goes.
pub struct Held {
    /// Its origin is the pointer.
    pub root: ContainerVisual,
    body: ContainerVisual,
}
impl Held {
    /// `grip` is the place in the picture the pointer has it by.
    pub fn new(gfx: &Rc<Gfx>, b: &Bitmap, (w, h): (f32, f32), grip: (f32, f32), k: f32, spring: Option<Spring>) -> Result<Held> {
        let body = afloat(gfx, w, h, k, |p| p.image(b, p.area(), 0.0, 1.0))?;
        body.SetCenterPoint(Vector3 { X: grip.0, Y: grip.1, Z: 0.0 })?;
        body.SetOffset(Vector3 { X: -grip.0, Y: -grip.1, Z: 0.0 })?;
        // The place below it can still be made out.
        body.SetOpacity(0.92)?;
        if spring.is_some() {
            scale(&body, Some(1.18), 1.0, spring, Duration::ZERO)?;
        }
        let root = gfx.compositor.CreateContainerVisual()?;
        root.Children()?.InsertAtTop(&body)?;
        Ok(Held { root, body })
    }
    pub fn at(&self, x: f32, y: f32) -> Result<()> {
        self.root.SetOffset(Vector3 { X: x, Y: y, Z: 0.0 })
    }
    pub fn lean(&self, degrees: f32, spring: Option<Spring>) -> Result<()> {
        go(&self.body, h!("RotationAngleInDegrees"), None, degrees, spring, Duration::ZERO)
    }
    /// It goes into what it was dropped on.
    pub fn leave(&self, spring: Option<Spring>, time: Duration) -> Result<()> {
        scale(&self.body, None, 0.35, spring, Duration::ZERO)?;
        fade(&self.body, None, 0.0, time, Duration::ZERO)
    }
}

/// A picture that flies from one place to another and shrinks on the way. `from` and `to` have the
/// same shape. A `fresh` one pops up where it starts. It is gone when `time` is over.
#[allow(clippy::too_many_arguments)]
pub fn fly(gfx: &Rc<Gfx>, b: &Bitmap, k: f32, from: Rect, to: Rect, radius: f32, fresh: bool, time: Duration) -> Result<ContainerVisual> {
    let c = &gfx.compositor;
    // It lands with the corners of the place it lands on.
    let q = radius * from.w / to.w.max(1.0);
    let v = afloat(gfx, from.w, from.h, k, |p| {
        let a = p.area();
        p.image(b, a, q / k, 1.0);
        p.stroke(a, q / k, 1.0, Color::WHITE.alpha(0.28));
    })?;
    // The way starts slowly and ends fast on one axis, the other way round on the other: a curve.
    let ease = |a: (f32, f32), b: (f32, f32)| c.CreateCubicBezierEasingFunction(Vector2 { X: a.0, Y: a.1 }, Vector2 { X: b.0, Y: b.1 });
    let (pop, side, down) = (ease((0.2, 0.9), (0.3, 1.0))?, ease((0.5, 0.0), (0.3, 1.0))?, ease((0.6, -0.12), (0.45, 1.0))?);
    let small = to.w / from.w.max(1.0);
    let keys = |name: &HSTRING, start: f32, there: f32, end: f32, on: &CubicBezierEasingFunction| -> Result<()> {
        let a = c.CreateScalarKeyFrameAnimation()?;
        if fresh {
            a.InsertKeyFrame(0.0, start)?;
            a.InsertKeyFrameWithEasingFunction(0.24, there, &pop)?;
        } else {
            a.InsertKeyFrame(0.0, there)?;
        }
        a.InsertKeyFrameWithEasingFunction(1.0, end, on)?;
        a.SetDuration(span(time))?;
        v.StartAnimation(name, &a)
    };
    let (x, y) = (from.cx() - from.w * 0.35, from.cy() - from.h * 0.35);
    keys(h!("Offset.X"), x, from.x, to.x, &side)?;
    keys(h!("Offset.Y"), y, from.y, to.y, &down)?;
    keys(h!("Scale.X"), 0.7, 1.0, small, &side)?;
    keys(h!("Scale.Y"), 0.7, 1.0, small, &side)?;
    if fresh {
        let a = c.CreateScalarKeyFrameAnimation()?;
        [(0.0, 0.0), (0.12, 1.0), (1.0, 1.0)].iter().try_for_each(|(t, o)| a.InsertKeyFrame(*t, *o))?;
        a.SetDuration(span(time))?;
        v.StartAnimation(h!("Opacity"), &a)?;
    }
    Ok(v)
}

/// Light that spreads from the point of a click inside a rounded place. Stays for `time`.
pub fn bloom(gfx: &Gfx, r: Rect, radius: f32, at: (f32, f32), col: Color, time: Duration) -> Result<ContainerVisual> {
    let c = &gfx.compositor;
    let spot = c.CreateContainerVisual()?;
    spot.SetOffset(Vector3 { X: r.x, Y: r.y, Z: 0.0 })?;
    spot.SetSize(Vector2 { X: r.w, Y: r.h })?;
    let geo = c.CreateRoundedRectangleGeometry()?;
    geo.SetSize(Vector2 { X: r.w, Y: r.h })?;
    let q = radius.min(r.w / 2.0).min(r.h / 2.0);
    geo.SetCornerRadius(Vector2 { X: q, Y: q })?;
    spot.SetClip(&c.CreateGeometricClipWithGeometry(&geo)?)?;
    let (x, y) = (at.0 - r.x, at.1 - r.y);
    // As far as the furthest corner.
    let reach = x.max(r.w - x).hypot(y.max(r.h - y)) * 1.35;
    let v = c.CreateSpriteVisual()?;
    v.SetSize(Vector2 { X: reach * 2.0, Y: reach * 2.0 })?;
    v.SetOffset(Vector3 { X: x - reach, Y: y - reach, Z: 0.0 })?;
    v.SetCenterPoint(Vector3 { X: reach, Y: reach, Z: 0.0 })?;
    v.SetBrush(&light(c, col)?)?;
    spot.Children()?.InsertAtTop(&v)?;
    crate::glass::zoom(&v, Some(0.12), 1.0, time)?;
    shine(&v, &[(0.0, 0.7), (0.15, 1.0), (0.4, 0.75), (1.0, 0.0)], time)?;
    Ok(spot)
}
/// Brightness over time.
fn shine(v: &SpriteVisual, keys: &[(f32, f32)], time: Duration) -> Result<()> {
    let a = v.Compositor()?.CreateScalarKeyFrameAnimation()?;
    keys.iter().try_for_each(|(t, k)| a.InsertKeyFrame(*t, *k))?;
    a.SetDuration(span(time))?;
    v.StartAnimation(h!("Opacity"), &a)
}

/// A glow on the edge of the screen where the pointer touches it.
pub struct Touch {
    pub visual: SpriteVisual,
    size: (f32, f32),
}
impl Touch {
    pub fn new(gfx: &Gfx, size: (f32, f32), col: Color) -> Result<Touch> {
        let c = &gfx.compositor;
        let visual = c.CreateSpriteVisual()?;
        visual.SetSize(Vector2 { X: size.0, Y: size.1 })?;
        visual.SetCenterPoint(Vector3 { X: size.0 / 2.0, Y: size.1 / 2.0, Z: 0.0 })?;
        visual.SetBrush(&light(c, col)?)?;
        visual.SetOpacity(0.0)?;
        Ok(Touch { visual, size })
    }
    pub fn tint(&self, col: Color) -> Result<()> {
        self.visual.SetBrush(&light(&self.visual.Compositor()?, col)?)
    }
    /// Light up around a point and go out again.
    pub fn at(&self, x: f32, y: f32, time: Duration) -> Result<()> {
        if time.is_zero() {
            return Ok(());
        }
        self.visual.SetOffset(Vector3 { X: x - self.size.0 / 2.0, Y: y - self.size.1 / 2.0, Z: 0.0 })?;
        shine(&self.visual, &[(0.0, 0.0), (0.16, 1.0), (1.0, 0.0)], time)?;
        crate::glass::zoom(&self.visual, Some(0.35), 1.0, time)
    }
    /// Stay lit around a point while hovered, and fade out again when left.
    pub fn hover(&self, x: f32, y: f32, on: bool, time: Duration) -> Result<()> {
        self.visual.SetOffset(Vector3 { X: x - self.size.0 / 2.0, Y: y - self.size.1 / 2.0, Z: 0.0 })?;
        if on {
            crate::glass::zoom(&self.visual, if time.is_zero() { None } else { Some(0.45) }, 1.0, time)?;
        }
        fade(&self.visual, None, if on { 1.0 } else { 0.0 }, time, Duration::ZERO)
    }
}

/// Continuously rotating arc spinner running entirely on the GPU compositor.
pub struct Spinner {
    pub visual: ContainerVisual,
}
impl Spinner {
    pub fn new(gfx: &Rc<Gfx>, size: f32, scale: f32, accent: Color, track: Color) -> Result<Spinner> {
        let c = &gfx.compositor;
        let visual = c.CreateContainerVisual()?;
        let px_size = (size * scale).round();
        visual.SetSize(Vector2 { X: px_size, Y: px_size })?;
        visual.SetCenterPoint(Vector3 { X: px_size / 2.0, Y: px_size / 2.0, Z: 0.0 })?;
        visual.SetOpacity(0.0)?;
        let halo = c.CreateSpriteVisual()?;
        let halo_size = px_size * 1.4;
        halo.SetSize(Vector2 { X: halo_size, Y: halo_size })?;
        halo.SetOffset(Vector3 { X: (px_size - halo_size) / 2.0, Y: (px_size - halo_size) / 2.0, Z: 0.0 })?;
        halo.SetBrush(&light(c, accent.alpha(0.32))?)?;
        visual.Children()?.InsertAtTop(&halo)?;
        let layer = gfx.layer()?;
        let (r, w) = (size * 0.34, 3.2);
        layer.paint(size, size, scale, |p| {
            let (cx, cy) = (size / 2.0, size / 2.0);
            p.arc(cx, cy, r, w, 0.0, 1.0, track);
            p.arc(cx, cy, r, w, 0.0, 0.72, accent);
            p.arc(cx, cy, r, w * 0.9, 0.56, 0.72, Color::WHITE.alpha(0.75));
        })?;
        visual.Children()?.InsertAtTop(&layer.visual)?;
        let spin = c.CreateScalarKeyFrameAnimation()?;
        let linear = c.CreateLinearEasingFunction()?;
        spin.InsertKeyFrameWithEasingFunction(0.0, 0.0, &linear)?;
        spin.InsertKeyFrameWithEasingFunction(1.0, 360.0, &linear)?;
        spin.SetDuration(span(Duration::from_millis(760)))?;
        spin.SetIterationBehavior(AnimationIterationBehavior::Forever)?;
        visual.StartAnimation(h!("RotationAngleInDegrees"), &spin)?;
        fade(&visual, Some(0.0), 1.0, Duration::from_millis(240), Duration::ZERO)?;
        crate::glass::zoom(&visual, Some(0.55), 1.0, Duration::from_millis(280))?;
        Ok(Spinner { visual })
    }
    pub fn center_at(&self, cx: f32, cy: f32) -> Result<()> {
        let s = self.visual.Size()?;
        self.visual.SetOffset(Vector3 { X: cx - s.X / 2.0, Y: cy - s.Y / 2.0, Z: 0.0 })
    }
    pub fn fade_out(&self, time: Duration) -> Result<()> {
        crate::glass::zoom(&self.visual, None, 0.35, time)?;
        fade(&self.visual, None, 0.0, time, Duration::ZERO)
    }
}

/// Glow particle ribbons streaming inward from all four screen corners to converge at `to` over ~2 seconds.
/// Returns `(visual, total_duration)`.
pub fn corner_gather(gfx: &Gfx, screen: (f32, f32), to: (f32, f32), scale: f32, accent: Color) -> Result<(ContainerVisual, Duration)> {
    let c = &gfx.compositor;
    let root = c.CreateContainerVisual()?;
    let ease_x = c.CreateCubicBezierEasingFunction(Vector2 { X: 0.22, Y: 0.0 }, Vector2 { X: 0.16, Y: 1.0 })?;
    let ease_y = c.CreateCubicBezierEasingFunction(Vector2 { X: 0.42, Y: 0.0 }, Vector2 { X: 0.16, Y: 1.0 })?;
    let glow_a = light(c, accent.alpha(0.95))?;
    let glow_b = light(c, accent.mix(Color::WHITE, 0.55).alpha(0.95))?;
    let glow_c = light(c, Color::WHITE.alpha(0.92))?;
    let flight = Duration::from_millis(1450);
    let corners = [(0.0, 0.0), (screen.0, 0.0), (0.0, screen.1), (screen.0, screen.1)];
    for (sx, sy) in corners {
        let (dx, dy) = (to.0 - sx, to.1 - sy);
        let len = dx.hypot(dy).max(1.0);
        // Slight orthogonal curve so the 4 ribbons swirl gracefully into the center.
        let (nx, ny) = (-dy / len, dx / len);
        let bend = 96.0 * scale;
        let (mid_x, mid_y) = (sx + dx * 0.48 + nx * bend, sy + dy * 0.48 + ny * bend);
        for trail in 0..12usize {
            let size = (34.0 - trail as f32 * 2.2).max(10.0) * scale;
            let half = size / 2.0;
            let delay = Duration::from_millis(trail as u64 * 42);
            let v = c.CreateSpriteVisual()?;
            v.SetSize(Vector2 { X: size, Y: size })?;
            v.SetCenterPoint(Vector3 { X: half, Y: half, Z: 0.0 })?;
            v.SetBrush(match trail % 3 {
                0 => &glow_b,
                1 => &glow_a,
                _ => &glow_c,
            })?;
            v.SetOpacity(0.0)?;
            let travel = |name: &HSTRING, s: f32, m: f32, e: f32, ef: &CubicBezierEasingFunction| -> Result<()> {
                let a = c.CreateScalarKeyFrameAnimation()?;
                a.InsertKeyFrame(0.0, s)?;
                a.InsertKeyFrameWithEasingFunction(0.46, m, ef)?;
                a.InsertKeyFrameWithEasingFunction(1.0, e, ef)?;
                a.SetDuration(span(flight))?;
                if !delay.is_zero() {
                    a.SetDelayTime(span(delay))?;
                    a.SetDelayBehavior(AnimationDelayBehavior::SetInitialValueBeforeDelay)?;
                }
                v.StartAnimation(name, &a)
            };
            travel(h!("Offset.X"), sx - half, mid_x - half, to.0 - half, &ease_x)?;
            travel(h!("Offset.Y"), sy - half, mid_y - half, to.1 - half, &ease_y)?;
            let pop = c.CreateScalarKeyFrameAnimation()?;
            for (t, k) in [(0.0, 0.30), (0.32, 1.25), (0.78, 0.90), (1.0, 0.18)] {
                pop.InsertKeyFrame(t, k)?;
            }
            pop.SetDuration(span(flight))?;
            if !delay.is_zero() {
                pop.SetDelayTime(span(delay))?;
                pop.SetDelayBehavior(AnimationDelayBehavior::SetInitialValueBeforeDelay)?;
            }
            v.StartAnimation(h!("Scale.X"), &pop)?;
            v.StartAnimation(h!("Scale.Y"), &pop)?;
            let fade_a = c.CreateScalarKeyFrameAnimation()?;
            for (t, k) in [(0.0, 0.0), (0.14, 1.0), (0.80, 0.94), (1.0, 0.0)] {
                fade_a.InsertKeyFrame(t, k)?;
            }
            fade_a.SetDuration(span(flight))?;
            if !delay.is_zero() {
                fade_a.SetDelayTime(span(delay))?;
                fade_a.SetDelayBehavior(AnimationDelayBehavior::SetInitialValueBeforeDelay)?;
            }
            v.StartAnimation(h!("Opacity"), &fade_a)?;
            root.Children()?.InsertAtTop(&v)?;
        }
    }
    // Pill-proportioned convergence flash right as the Install Aimbar pill materializes.
    let (bw, bh) = (168.0 * scale, 86.0 * scale);
    let burst = c.CreateSpriteVisual()?;
    burst.SetSize(Vector2 { X: bw, Y: bh })?;
    burst.SetOffset(Vector3 { X: to.0 - bw / 2.0, Y: to.1 - bh / 2.0, Z: 0.0 })?;
    burst.SetCenterPoint(Vector3 { X: bw / 2.0, Y: bh / 2.0, Z: 0.0 })?;
    burst.SetBrush(&light(c, accent.mix(Color::WHITE, 0.42).alpha(0.92))?)?;
    burst.SetOpacity(0.0)?;
    let burst_delay = Duration::from_millis(1460);
    let burst_dur = Duration::from_millis(480);
    let b_anim = |keys: &[(f32, f32)], name: &HSTRING| -> Result<()> {
        let a = c.CreateScalarKeyFrameAnimation()?;
        for (t, k) in keys {
            a.InsertKeyFrame(*t, *k)?;
        }
        a.SetDuration(span(burst_dur))?;
        a.SetDelayTime(span(burst_delay))?;
        a.SetDelayBehavior(AnimationDelayBehavior::SetInitialValueBeforeDelay)?;
        burst.StartAnimation(name, &a)
    };
    b_anim(&[(0.0, 0.20), (0.36, 1.32), (1.0, 0.92)], h!("Scale.X"))?;
    b_anim(&[(0.0, 0.20), (0.36, 1.32), (1.0, 0.92)], h!("Scale.Y"))?;
    b_anim(&[(0.0, 0.0), (0.24, 0.95), (1.0, 0.0)], h!("Opacity"))?;
    root.Children()?.InsertAtTop(&burst)?;
    Ok((root, Duration::from_millis(2050)))
}

/// Liquid orb melt that streams comet-like droplets to each island sequentially and ripples on arrival.
/// Returns `(visual, total_duration)`.
pub fn liquid_build(gfx: &Gfx, from: (f32, f32), islands: &[(Rect, Duration)], scale: f32, accent: Color) -> Result<(ContainerVisual, Duration)> {
    let c = &gfx.compositor;
    let root = c.CreateContainerVisual()?;
    if islands.is_empty() {
        return Ok((root, Duration::ZERO));
    }
    // Orb melt core at `from` so there is zero gap when the spinning orb dissolves.
    let core_size = 78.0 * scale;
    let core_half = core_size / 2.0;
    let core = c.CreateSpriteVisual()?;
    core.SetSize(Vector2 { X: core_size, Y: core_size })?;
    core.SetOffset(Vector3 { X: from.0 - core_half, Y: from.1 - core_half, Z: 0.0 })?;
    core.SetCenterPoint(Vector3 { X: core_half, Y: core_half, Z: 0.0 })?;
    core.SetBrush(&light(c, accent.mix(Color::WHITE, 0.35).alpha(0.88))?)?;
    core.SetOpacity(0.88)?;
    let core_dur = Duration::from_millis(340);
    let core_scale = c.CreateScalarKeyFrameAnimation()?;
    for (t, v) in [(0.0, 1.0), (0.22, 1.18), (1.0, 0.15)] {
        core_scale.InsertKeyFrame(t, v)?;
    }
    core_scale.SetDuration(span(core_dur))?;
    core.StartAnimation(h!("Scale.X"), &core_scale)?;
    core.StartAnimation(h!("Scale.Y"), &core_scale)?;
    let core_fade = c.CreateScalarKeyFrameAnimation()?;
    for (t, v) in [(0.0, 0.88), (0.28, 0.95), (1.0, 0.0)] {
        core_fade.InsertKeyFrame(t, v)?;
    }
    core_fade.SetDuration(span(core_dur))?;
    core.StartAnimation(h!("Opacity"), &core_fade)?;
    root.Children()?.InsertAtTop(&core)?;

    let ease_x = c.CreateCubicBezierEasingFunction(Vector2 { X: 0.28, Y: 0.0 }, Vector2 { X: 0.22, Y: 1.0 })?;
    let ease_y = c.CreateCubicBezierEasingFunction(Vector2 { X: 0.44, Y: 0.0 }, Vector2 { X: 0.18, Y: 1.0 })?;
    let glow_a = light(c, accent.alpha(0.95))?;
    let glow_b = light(c, accent.mix(Color::WHITE, 0.55).alpha(0.95))?;
    let glow_c = light(c, Color::WHITE.alpha(0.90))?;
    let flight = Duration::from_millis(420);
    let ripple_dur = Duration::from_millis(440);
    let n = islands.len().max(1) as f32;

    for (idx, &(r, arrive)) in islands.iter().enumerate() {
        let base_delay = arrive.saturating_sub(flight);
        let side = (idx as f32 - (n - 1.0) * 0.5) / n.max(1.0);
        let arch_x = side * 46.0 * scale;
        // 8 tightly chained droplets forming a continuous liquid ribbon.
        for trail in 0..8usize {
            let size = (26.0 - trail as f32 * 2.2).max(9.0) * scale;
            let half = size / 2.0;
            let spread = (trail as f32 / 7.0 - 0.5) * r.w * 0.42;
            let (tx, ty) = (r.cx() + spread, r.cy());
            let (mid_x, mid_y) = (from.0 + (tx - from.0) * 0.40 + arch_x, from.1 + (ty - from.1) * 0.46 - 20.0 * scale);
            let delay = base_delay + Duration::from_millis(trail as u64 * 22);
            let v = c.CreateSpriteVisual()?;
            v.SetSize(Vector2 { X: size, Y: size })?;
            v.SetCenterPoint(Vector3 { X: half, Y: half, Z: 0.0 })?;
            v.SetBrush(match trail % 3 {
                0 => &glow_b,
                1 => &glow_a,
                _ => &glow_c,
            })?;
            v.SetOpacity(0.0)?;
            let travel = |name: &HSTRING, s: f32, m: f32, e: f32, ef: &CubicBezierEasingFunction| -> Result<()> {
                let a = c.CreateScalarKeyFrameAnimation()?;
                a.InsertKeyFrame(0.0, s)?;
                a.InsertKeyFrameWithEasingFunction(0.45, m, ef)?;
                a.InsertKeyFrameWithEasingFunction(1.0, e, ef)?;
                a.SetDuration(span(flight))?;
                if !delay.is_zero() {
                    a.SetDelayTime(span(delay))?;
                    a.SetDelayBehavior(AnimationDelayBehavior::SetInitialValueBeforeDelay)?;
                }
                v.StartAnimation(name, &a)
            };
            travel(h!("Offset.X"), from.0 - half, mid_x - half, tx - half, &ease_x)?;
            travel(h!("Offset.Y"), from.1 - half, mid_y - half, ty - half, &ease_y)?;
            let pop = c.CreateScalarKeyFrameAnimation()?;
            for (t, k) in [(0.0, 0.35), (0.28, 1.25), (0.72, 0.90), (1.0, 0.20)] {
                pop.InsertKeyFrame(t, k)?;
            }
            pop.SetDuration(span(flight))?;
            if !delay.is_zero() {
                pop.SetDelayTime(span(delay))?;
                pop.SetDelayBehavior(AnimationDelayBehavior::SetInitialValueBeforeDelay)?;
            }
            v.StartAnimation(h!("Scale.X"), &pop)?;
            v.StartAnimation(h!("Scale.Y"), &pop)?;
            let fade_a = c.CreateScalarKeyFrameAnimation()?;
            for (t, k) in [(0.0, 0.0), (0.14, 1.0), (0.78, 0.95), (1.0, 0.0)] {
                fade_a.InsertKeyFrame(t, k)?;
            }
            fade_a.SetDuration(span(flight))?;
            if !delay.is_zero() {
                fade_a.SetDelayTime(span(delay))?;
                fade_a.SetDelayBehavior(AnimationDelayBehavior::SetInitialValueBeforeDelay)?;
            }
            v.StartAnimation(h!("Opacity"), &fade_a)?;
            root.Children()?.InsertAtTop(&v)?;
        }

        // Arrival liquid ripple/flash centered on the island.
        let (rw, rh) = (r.w + 52.0 * scale, r.h + 46.0 * scale);
        let ripple = c.CreateSpriteVisual()?;
        ripple.SetSize(Vector2 { X: rw, Y: rh })?;
        ripple.SetOffset(Vector3 { X: r.cx() - rw / 2.0, Y: r.cy() - rh / 2.0, Z: 0.0 })?;
        ripple.SetCenterPoint(Vector3 { X: rw / 2.0, Y: rh / 2.0, Z: 0.0 })?;
        ripple.SetBrush(&light(c, accent.mix(Color::WHITE, 0.35).alpha(0.75))?)?;
        ripple.SetOpacity(0.0)?;
        let r_delay = arrive.saturating_sub(Duration::from_millis(30));
        let r_scale = |keys: &[(f32, f32)], name: &HSTRING| -> Result<()> {
            let a = c.CreateScalarKeyFrameAnimation()?;
            for (t, k) in keys {
                a.InsertKeyFrame(*t, *k)?;
            }
            a.SetDuration(span(ripple_dur))?;
            if !r_delay.is_zero() {
                a.SetDelayTime(span(r_delay))?;
                a.SetDelayBehavior(AnimationDelayBehavior::SetInitialValueBeforeDelay)?;
            }
            ripple.StartAnimation(name, &a)
        };
        r_scale(&[(0.0, 0.22), (0.45, 1.14), (1.0, 1.0)], h!("Scale.X"))?;
        r_scale(&[(0.0, 0.38), (0.45, 1.10), (1.0, 1.0)], h!("Scale.Y"))?;
        r_scale(&[(0.0, 0.0), (0.20, 0.92), (1.0, 0.0)], h!("Opacity"))?;
        root.Children()?.InsertAtTop(&ripple)?;
    }
    let total = islands.iter().map(|(_, a)| *a).max().unwrap_or_default() + Duration::from_millis(420);
    Ok((root, total))
}

/// Full-screen dim scrim that keeps the region around the bar brightened with a soft luminous aura.
pub struct Spotlight {
    pub visual: ContainerVisual,
}
impl Spotlight {
    pub fn new(gfx: &Gfx, screen: (f32, f32), bar_bounds: Rect, scale: f32, accent: Color, time: Duration) -> Result<Spotlight> {
        let c = &gfx.compositor;
        let visual = c.CreateContainerVisual()?;
        visual.SetSize(Vector2 { X: screen.0, Y: screen.1 })?;
        let center = Vector2 { X: bar_bounds.cx(), Y: bar_bounds.cy() };

        // Scrim with transparent cutout over the bar.
        let scrim = c.CreateSpriteVisual()?;
        scrim.SetSize(Vector2 { X: screen.0, Y: screen.1 })?;
        let sb = c.CreateRadialGradientBrush()?;
        sb.SetMappingMode(CompositionMappingMode::Absolute)?;
        sb.SetExtendMode(CompositionGradientExtendMode::Clamp)?;
        sb.SetEllipseCenter(center)?;
        sb.SetEllipseRadius(Vector2 { X: (bar_bounds.w * 0.5 + 115.0 * scale).max(160.0 * scale), Y: (bar_bounds.h * 0.5 + 78.0 * scale).max(96.0 * scale) })?;
        let dark = smooth_shapes::color::rgb(0x060a12);
        let clear = Color::BLACK.alpha(0.0);
        for (at, col) in [(0.0, clear), (0.55, clear), (0.76, dark.alpha(0.28)), (0.92, dark.alpha(0.56)), (1.0, dark.alpha(0.70))] {
            sb.ColorStops()?.Append(&c.CreateColorGradientStopWithOffsetAndColor(at, ui_color(col))?)?;
        }
        scrim.SetBrush(&sb)?;
        visual.Children()?.InsertAtTop(&scrim)?;

        // Soft luminous aura hugging the bar.
        let aura = c.CreateSpriteVisual()?;
        aura.SetSize(Vector2 { X: screen.0, Y: screen.1 })?;
        let ab = c.CreateRadialGradientBrush()?;
        ab.SetMappingMode(CompositionMappingMode::Absolute)?;
        ab.SetExtendMode(CompositionGradientExtendMode::Clamp)?;
        ab.SetEllipseCenter(center)?;
        ab.SetEllipseRadius(Vector2 { X: (bar_bounds.w * 0.5 + 90.0 * scale).max(140.0 * scale), Y: (bar_bounds.h * 0.5 + 54.0 * scale).max(76.0 * scale) })?;
        for (at, col) in [(0.0, accent.mix(Color::WHITE, 0.42).alpha(0.32)), (0.58, accent.alpha(0.14)), (1.0, accent.alpha(0.0))] {
            ab.ColorStops()?.Append(&c.CreateColorGradientStopWithOffsetAndColor(at, ui_color(col))?)?;
        }
        aura.SetBrush(&ab)?;
        visual.Children()?.InsertAtTop(&aura)?;

        if time.is_zero() {
            visual.SetOpacity(1.0)?;
        } else {
            visual.SetOpacity(0.0)?;
            fade(&visual, Some(0.0), 1.0, time, Duration::ZERO)?;
        }
        Ok(Spotlight { visual })
    }
    pub fn fade_out(&self, time: Duration) -> Result<()> {
        fade(&self.visual, None, 0.0, time, Duration::ZERO)
    }
}
