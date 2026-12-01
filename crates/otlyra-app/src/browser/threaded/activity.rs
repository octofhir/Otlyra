//! Foreground navigation feedback. Its own thin layer keeps animation damage
//! out of the document and does not rebuild the toolbar or the sidebar.

use std::sync::Arc;

use otlyra_gfx::{DisplayList, peniko::Color};
use otlyra_platform::{LayerId, LayerRect, SceneLayer};

use crate::widget::{Rect, fill};

/// Indeterminate activity, not an estimate of the bytes or work left.
pub(super) const LAYER_NAVIGATION_ACTIVITY: LayerId = LayerId(6);

#[derive(Clone, Copy, PartialEq)]
struct Paint {
    rect: LayerRect,
    start: u32,
    span: u32,
    accent: Color,
    track: Color,
}

#[derive(Default)]
pub(super) struct ActivityRail {
    cached: Option<(Paint, Arc<DisplayList>)>,
    epoch: u64,
}

impl ActivityRail {
    /// `elapsed` is absent under Reduce Motion: show the same mark without
    /// requesting frames or changing its position.
    pub(super) fn layer(
        &mut self,
        rect: LayerRect,
        elapsed: Option<f64>,
        accent: Color,
        track: Color,
    ) -> Option<SceneLayer> {
        if rect.is_empty() {
            return None;
        }
        let span = (rect.width / 4).max(1);
        let fraction = elapsed.map_or(0.5, |seconds| {
            (1.0 - (seconds * std::f64::consts::TAU / 1.8).cos()) / 2.0
        });
        let start = (f64::from(rect.width - span) * fraction).round() as u32;
        let paint = Paint {
            rect,
            start,
            span,
            accent,
            track,
        };
        if self
            .cached
            .as_ref()
            .is_none_or(|(previous, _)| *previous != paint)
        {
            let mut list = DisplayList::new();
            let (x, y, height) = (f64::from(rect.x), f64::from(rect.y), f64::from(rect.height));
            fill(
                &mut list,
                Rect::new(x, y, f64::from(rect.width), height),
                track,
                0.0,
            );
            fill(
                &mut list,
                Rect::new(x + f64::from(start), y, f64::from(span), height),
                accent,
                0.0,
            );
            self.cached = Some((paint, Arc::new(list)));
            self.epoch = self.epoch.wrapping_add(1);
        }
        Some(SceneLayer {
            id: LAYER_NAVIGATION_ACTIVITY,
            rect,
            epoch: self.epoch,
            list: Arc::clone(&self.cached.as_ref()?.1),
            offsets: Vec::new(),
            background: None,
            dirty: None,
        })
    }
}
