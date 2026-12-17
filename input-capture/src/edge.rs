//! Maps the cursor between the outer edges of the screens of two devices.
//!
//! The cursor leaves and enters at the outermost edge of all displays. Only the
//! displays that touch this edge count, so that the range which the cursor can
//! cross on one device corresponds to the whole range on the other one.

use crate::{CROSSING_MAX, Position};

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Display {
    pub(crate) left: f64,
    pub(crate) top: f64,
    /// exclusive
    pub(crate) right: f64,
    /// exclusive
    pub(crate) bottom: f64,
}

impl Display {
    /// coordinate of the edge at `pos`, larger values are further outside
    fn outside(&self, pos: Position) -> f64 {
        match pos {
            Position::Left => -self.left,
            Position::Right => self.right,
            Position::Top => -self.top,
            Position::Bottom => self.bottom,
        }
    }

    /// first and last pixel along the edge at `pos`
    fn along(&self, pos: Position) -> (f64, f64) {
        match pos {
            Position::Left | Position::Right => (self.top, self.bottom - 1.),
            Position::Top | Position::Bottom => (self.left, self.right - 1.),
        }
    }
}

/// displays at the outermost edge and the range of all of them along this edge
fn outermost(displays: &[Display], pos: Position) -> Option<(Vec<Display>, f64, f64)> {
    let edge = displays.iter().map(|d| d.outside(pos)).reduce(f64::max)?;
    let touching = displays.iter().filter(|d| d.outside(pos) == edge);
    let touching: Vec<_> = touching.copied().collect();
    let start = touching.iter().map(|d| d.along(pos).0).reduce(f64::min)?;
    let end = touching.iter().map(|d| d.along(pos).1).reduce(f64::max)?;
    Some((touching, start, end))
}

/// where `point` is along the edge at `pos`, from 0 to [`CROSSING_MAX`]
pub(crate) fn crossing(displays: &[Display], pos: Position, point: (f64, f64)) -> Option<u16> {
    let (_, start, end) = outermost(displays, pos)?;
    let along = match pos {
        Position::Left | Position::Right => point.1,
        Position::Top | Position::Bottom => point.0,
    };
    let fraction = ((along - start) / (end - start).max(1.)).clamp(0., 1.);
    Some((fraction * CROSSING_MAX as f64).round() as u16)
}

/// The point that belongs to `crossing` at the edge at `pos`. It is one pixel
/// inside, so that only a movement towards the edge crosses it again.
pub(crate) fn entry_point(
    displays: &[Display],
    pos: Position,
    crossing: u16,
) -> Option<(f64, f64)> {
    let (touching, start, end) = outermost(displays, pos)?;
    let along = start + (crossing as f64 / CROSSING_MAX as f64).min(1.) * (end - start);
    // there may be a gap between the displays
    let clamped = touching.iter().map(|d| {
        let (first, last) = d.along(pos);
        (d, along.round().clamp(first, last))
    });
    let (display, along) =
        clamped.min_by(|(_, a), (_, b)| (a - along).abs().total_cmp(&(b - along).abs()))?;
    Some(match pos {
        Position::Left => (display.left + 1., along),
        Position::Right => (display.right - 2., along),
        Position::Top => (along, display.top + 1.),
        Position::Bottom => (along, display.bottom - 2.),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use Position::*;

    fn display(left: f64, top: f64, width: f64, height: f64) -> Display {
        Display {
            left,
            top,
            right: left + width,
            bottom: top + height,
        }
    }

    #[test]
    fn same_relative_height_on_the_other_device() {
        let small = [display(0., 0., 1920., 1080.)];
        let large = [display(0., 0., 3840., 2160.)];
        let enter = |y| entry_point(&large, Right, crossing(&small, Left, (0., y)).unwrap());
        assert_eq!(enter(0.), Some((3838., 0.)));
        assert_eq!(enter(1079.), Some((3838., 2159.)));
        assert_eq!(enter(270.), Some((3838., 540.)));
    }

    #[test]
    fn returns_to_the_same_pixel() {
        let displays = [display(-300., -200., 2560., 1440.)];
        for pos in [Left, Right, Top, Bottom] {
            for n in 0..1440 {
                let (x, y) = (-300. + n as f64, -200. + n as f64);
                let back = crossing(&displays, pos, (x, y)).unwrap();
                let back = entry_point(&displays, pos, back).unwrap();
                match pos {
                    Left | Right => assert_eq!(back.1, y),
                    Top | Bottom => assert_eq!(back.0, x),
                }
            }
        }
    }

    #[test]
    fn only_outermost_displays_count() {
        // the display on the left is lower than the main display
        let displays = [
            display(0., 0., 1000., 2000.),
            display(-500., 800., 500., 400.),
        ];
        assert_eq!(crossing(&displays, Left, (-500., 800.)), Some(0));
        assert_eq!(
            crossing(&displays, Left, (-500., 1199.)),
            Some(CROSSING_MAX)
        );
        assert_eq!(entry_point(&displays, Left, 0), Some((-499., 800.)));
        assert_eq!(entry_point(&displays, Right, 0), Some((998., 0.)));
    }

    #[test]
    fn gaps_lead_to_the_nearest_display() {
        // 100 pixels, a gap of 100 pixels, and 100 pixels
        let displays = [display(0., 0., 50., 100.), display(0., 200., 50., 100.)];
        let at = |fraction: f64| {
            entry_point(&displays, Left, (fraction * CROSSING_MAX as f64) as u16).unwrap()
        };
        assert_eq!(at(0.4), (1., 99.));
        assert_eq!(at(0.6), (1., 200.));
    }

    #[test]
    fn values_outside_the_range_stay_on_the_display() {
        let displays = [display(0., 0., 100., 100.)];
        assert_eq!(crossing(&displays, Left, (0., -20.)), Some(0));
        assert_eq!(crossing(&displays, Left, (0., 500.)), Some(CROSSING_MAX));
        assert_eq!(entry_point(&displays, Left, u16::MAX), Some((1., 99.)));
        assert_eq!(entry_point(&[], Left, 0), None);
    }
}
