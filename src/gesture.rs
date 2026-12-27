//! Pure input semantics matching the approved floating panel.
//! The native window maps hit-tested controls to Target and sends physical
//! button masks. Pointer motion never changes a level.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Target {
    Audio(String),
    Brightness(String),
    Opacity,
    Other,
}
impl Target {
    fn dial(&self) -> bool { !matches!(self, Self::Other) }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MouseButton { Left, Right }
impl MouseButton {
    fn bit(self) -> u8 { if self == Self::Left { 1 } else { 2 } }
}
#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    ToggleMute(String),
    AdjustAudio { source: String, delta: f64 },
    AdjustBrightness { display: String, delta: i32, linked: bool },
    AdjustOpacity(i32),
}
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Release {
    pub suppress_click: bool,
    pub action: Option<Action>,
}
#[derive(Clone, Debug)]
struct Press {
    target: Target,
    x: f64,
    y: f64,
    center: bool,
    moved: bool,
}
#[derive(Clone, Debug, Default)]
pub struct GestureState {
    held: u8,
    consumed: u8,
    left_press: Option<Press>,
}
const DRAG_THRESHOLD: f64 = 4.0;
fn displacement(ax: f64, ay: f64, bx: f64, by: f64) -> bool {
    !ax.is_finite() || !ay.is_finite() || !bx.is_finite() || !by.is_finite() ||
        (ax - bx).hypot(ay - by) >= DRAG_THRESHOLD
}
fn default_rounded(delta: f64) -> i32 {
    let amount = (delta.abs() / 25.0).round().max(1.0);
    (delta.signum() * amount) as i32
}
fn fixed_delta(delta: f64, step: u8) -> i32 {
    let step = if step == 0 { 25 } else { step.min(100) };
    (delta.signum() * f64::from(step)) as i32
}
impl GestureState {
    pub fn down(&mut self, button: MouseButton, target: &Target, center: bool, x: f64, y: f64) {
        let bit = button.bit();
        // Duplicate native notifications within a press never re-arm a
        // wheel-consumed button. A genuine new press clears only its bit.
        if self.held & bit != 0 { return; }
        self.consumed &= !bit;
        self.held |= bit;
        if button == MouseButton::Left {
            self.left_press = Some(Press {
                target: target.clone(), x, y,
                center: center && self.held & 2 == 0,
                moved: !x.is_finite() || !y.is_finite(),
            });
        } else if let Some(p) = &mut self.left_press {
            // A second button, even without a wheel, is not a deliberate
            // single-button center click.
            p.moved = true;
        }
    }

    /// Mouse movement may only invalidate a pending mute click.
    pub fn move_to(&mut self, x: f64, y: f64) {
        if let Some(p) = &mut self.left_press {
            if displacement(p.x, p.y, x, y) { p.moved = true; }
        }
    }
    pub fn leave(&mut self) {
        if let Some(p) = &mut self.left_press { p.moved = true; }
    }

    pub fn up(&mut self, button: MouseButton, target: &Target, center: bool, x: f64, y: f64) -> Release {
        let bit = button.bit();
        let used = self.consumed & bit != 0;
        self.held &= !bit;
        if button == MouseButton::Right {
            return Release { suppress_click: used, action: None };
        }
        let press = self.left_press.take();
        let on_dial = press.as_ref().is_some_and(|p| p.target.dial()) || target.dial();
        let mut action = None;
        if !used && self.held & 2 == 0 && center {
            if let Some(p) = &press {
                if p.target == *target && p.center && !p.moved && !displacement(p.x, p.y, x, y) {
                    if let Target::Audio(source) = target {
                        action = Some(Action::ToggleMute(source.clone()));
                    }
                }
            }
        }
        // Host handles ordinary buttons/editing separately. Never allow a
        // trailing button click on an audio/brightness/opacity dial.
        Release { suppress_click: used || on_dial, action }
    }

    /// Windows wheel delta is signed: positive = scroll up/increase.
    /// The low word of WM_MOUSEWHEEL is authoritative for L/R button
    /// membership, not a stale remembered button mask.
    pub fn wheel(
        &mut self, target: &Target, delta: f64, buttons: u8, ctrl_or_meta: bool, horizontal: bool,
        audio_step: u8, brightness_step: u8,
    ) -> Option<Action> {
        if ctrl_or_meta || horizontal || !delta.is_finite() || delta == 0.0 || delta.abs() > i16::MAX as f64 {
            return None;
        }
        let buttons = buttons & 3;
        let fixed = buttons & 2 != 0;
        let action = match target {
            Target::Audio(source) => Action::AdjustAudio {
                source: source.clone(),
                delta: if fixed { f64::from(fixed_delta(delta, audio_step)) } else { delta / 25.0 },
            },
            Target::Brightness(display) => Action::AdjustBrightness {
                display: display.clone(),
                delta: if fixed { fixed_delta(delta, brightness_step) } else { default_rounded(delta) },
                linked: buttons & 1 != 0,
            },
            Target::Opacity => Action::AdjustOpacity(default_rounded(delta)),
            Target::Other => return None,
        };
        // Retain through release (and a possible context-menu notification).
        self.consumed |= buttons;
        if buttons & 1 != 0 {
            if let Some(p) = &mut self.left_press { p.moved = true; }
        }
        Some(action)
    }

    /// WM_CAPTURECHANGED occurs after normal ReleaseCapture too; preserve
    /// consumed right state until a new press so a trailing context menu is
    /// suppressed even when release occurred outside the dial.
    pub fn capture_lost(&mut self) {
        self.held = 0;
        self.left_press = None;
    }
    /// Actual deactivation/blur ends the complete gesture.
    pub fn cancel(&mut self) { *self = Self::default(); }
    pub fn suppress_context_menu(&self) -> bool { self.consumed & 2 != 0 }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn audio() -> Target { Target::Audio("Music".into()) }
    fn brightness() -> Target { Target::Brightness("2".into()) }
    fn wheel(s:&mut GestureState,t:&Target,d:f64,b:u8)->Option<Action> {
        s.wheel(t,d,b,false,false,25,17)
    }
    #[test]
    fn center_mutes_only_same_source_deliberate_tap() {
        let mut s=GestureState::default();let a=audio();
        s.down(MouseButton::Left,&a,true,10.,10.);
        let r=s.up(MouseButton::Left,&a,true,11.,11.);
        assert!(r.suppress_click);
        assert_eq!(r.action,Some(Action::ToggleMute("Music".into())));
        s.down(MouseButton::Left,&a,true,10.,10.);
        assert!(s.up(MouseButton::Left,&Target::Audio("Game".into()),true,10.,10.).action.is_none());
    }
    #[test]
    fn ring_click_drag_leave_and_other_buttons_never_mute() {
        let mut s=GestureState::default();let a=audio();
        s.down(MouseButton::Left,&a,false,10.,10.);
        assert!(s.up(MouseButton::Left,&a,true,10.,10.).action.is_none());
        s.down(MouseButton::Left,&a,true,10.,10.);s.move_to(14.,10.);s.move_to(10.,10.);
        assert!(s.up(MouseButton::Left,&a,true,10.,10.).action.is_none());
        s.down(MouseButton::Left,&a,true,10.,10.);s.leave();
        assert!(s.up(MouseButton::Left,&a,true,10.,10.).action.is_none());
        s.down(MouseButton::Left,&a,true,10.,10.);s.down(MouseButton::Right,&a,true,10.,10.);
        s.up(MouseButton::Right,&a,true,10.,10.);
        assert!(s.up(MouseButton::Left,&a,true,10.,10.).action.is_none());
    }
    #[test]
    fn audio_normal_left_right_and_both_wheel() {
        let mut s=GestureState::default();let a=audio();
        for (buttons,expected) in [(0,4.8),(1,4.8),(2,25.0),(3,25.0)] {
            assert_eq!(wheel(&mut s,&a,120.,buttons),Some(Action::AdjustAudio{source:"Music".into(),delta:expected}));
        }
        assert_eq!(wheel(&mut s,&a,-360.,2),Some(Action::AdjustAudio{source:"Music".into(),delta:-25.0}));
    }
    #[test]
    fn brightness_relative_groups_and_fixed_points() {
        let mut s=GestureState::default();let b=brightness();
        for (buttons,delta,linked) in [(0,5,false),(1,5,true),(2,17,false),(3,17,true)] {
            assert_eq!(wheel(&mut s,&b,120.,buttons),Some(Action::AdjustBrightness{display:"2".into(),delta,linked}));
        }
        assert_eq!(wheel(&mut s,&b,-360.,3),Some(Action::AdjustBrightness{display:"2".into(),delta:-17,linked:true}));
        assert_eq!(wheel(&mut s,&Target::Opacity,120.,3),Some(Action::AdjustOpacity(5)));
    }
    #[test]
    fn opacity_zero_boundary_delta_stays_signed_and_does_not_route_device_action() {
        let t=Target::Opacity;
        for buttons in 0..=3 {
            let mut s=GestureState::default();
            if buttons & 1 != 0 { s.down(MouseButton::Left,&t,true,0.,0.); }
            if buttons & 2 != 0 { s.down(MouseButton::Right,&t,true,0.,0.); }
            let mut level = 5i32;
            for input in [-120.,-120.,120.] {
                let expected=if input<0. {-5} else {5};
                let action=wheel(&mut s,&t,input,buttons);
                assert_eq!(action,Some(Action::AdjustOpacity(expected)));
                if let Some(Action::AdjustOpacity(delta))=action { level=(level+delta).clamp(0,100); }
            }
            // Check the host's 0..100 boundary changes only opacity. Both
            // mouse wheel chords still use the default step, not either
            // custom hardware step; no trailing click can toggle a device.
            assert_eq!(level,5);
            if buttons & 1 != 0 { assert!(s.up(MouseButton::Left,&t,true,0.,0.).action.is_none()); }
            if buttons & 2 != 0 { assert!(s.up(MouseButton::Right,&t,true,0.,0.).action.is_none()); }
        }
    }
    #[test]
    fn left_wheel_release_never_also_mutes() {
        let mut s=GestureState::default();let a=audio();
        s.down(MouseButton::Left,&a,true,10.,10.);wheel(&mut s,&a,120.,1);
        // Native duplicate down must not rearm the press.
        s.down(MouseButton::Left,&a,true,10.,10.);
        let r=s.up(MouseButton::Left,&a,true,10.,10.);
        assert!(r.suppress_click && r.action.is_none());
        s.down(MouseButton::Left,&a,true,10.,10.);
        assert_eq!(s.up(MouseButton::Left,&a,true,10.,10.).action,Some(Action::ToggleMute("Music".into())));
    }
    #[test]
    fn both_press_orders_and_outside_context_releases() {
        for (first,second) in [(MouseButton::Left,MouseButton::Right),(MouseButton::Right,MouseButton::Left)] {
            let mut s=GestureState::default();let a=audio();
            s.down(first,&a,true,10.,10.);s.down(second,&a,true,10.,10.);
            assert_eq!(wheel(&mut s,&a,120.,3),Some(Action::AdjustAudio{source:"Music".into(),delta:25.}));
            let r1=s.up(first,&Target::Other,false,100.,100.);
            let r2=s.up(second,&Target::Other,false,100.,100.);
            assert!(r1.suppress_click && r2.suppress_click && r1.action.is_none() && r2.action.is_none());
            s.capture_lost();assert!(s.suppress_context_menu());
            s.down(MouseButton::Right,&a,false,10.,10.);assert!(!s.suppress_context_menu());
            assert!(!s.up(MouseButton::Right,&a,false,10.,10.).suppress_click);
        }
    }
    #[test]
    fn direct_brightness_opacity_click_and_drag_never_adjust() {
        let mut s=GestureState::default();
        for t in [brightness(),Target::Opacity] {
            s.down(MouseButton::Left,&t,true,20.,20.);
            s.move_to(200.,100.);
            let r=s.up(MouseButton::Left,&t,true,20.,20.);
            assert!(r.suppress_click && r.action.is_none());
        }
        s.down(MouseButton::Left,&Target::Other,false,0.,0.);
        assert!(!s.up(MouseButton::Left,&Target::Other,false,0.,0.).suppress_click);
    }
    #[test]
    fn true_mousewheel_mask_not_stale_held_and_invalid_wheels() {
        let mut s=GestureState::default();let a=audio();
        s.down(MouseButton::Right,&a,false,0.,0.);
        assert_eq!(wheel(&mut s,&a,120.,0),Some(Action::AdjustAudio{source:"Music".into(),delta:4.8}));
        assert!(!s.suppress_context_menu());
        assert!(s.wheel(&a,120.,2,true,false,25,25).is_none());
        assert!(s.wheel(&a,120.,2,false,true,25,25).is_none());
        assert!(wheel(&mut s,&a,0.,2).is_none());
        assert!(wheel(&mut s,&a,f64::NAN,2).is_none());
        assert!(wheel(&mut s,&Target::Other,120.,2).is_none());
        assert!(!s.suppress_context_menu());
        s.cancel();
        assert!(!s.suppress_context_menu());
    }
}

