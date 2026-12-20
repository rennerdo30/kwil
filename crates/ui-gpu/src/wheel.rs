/// Two fractional row remainders, tied to the current input coordinate space.
#[derive(Default)]
pub struct Wheel {
    context: Option<[u64; 5]>,
    remainder: [f64; 2],
}
impl Wheel {
    pub fn clear(&mut self) {
        self.context = None;
        self.remainder = [0.0; 2];
    }
    pub fn take(&mut self, context: [u64; 5], x: f64, y: f64) -> (i64, i64) {
        if self.context != Some(context) {
            self.clear();
            self.context = Some(context);
        }
        let mut output = [0; 2];
        for (axis, delta) in [x, y].into_iter().enumerate() {
            if !delta.is_finite() {
                self.remainder[axis] = 0.0;
                continue;
            }
            let sum = self.remainder[axis] + delta;
            output[axis] = sum as i64;
            self.remainder[axis] = sum.fract();
        }
        (output[0], output[1])
    }

    /// Accumulate a vertical scroll gesture (either discrete line notches or
    /// smooth pixel deltas) into whole row steps. Positive return means down.
    pub fn take_vertical(
        &mut self,
        context: [u64; 5],
        line_y: Option<f64>,
        pixel_y: Option<f64>,
        px_per_row: f64,
        lines_per_notch: f64,
    ) -> i64 {
        let rows = if let Some(lines) = line_y {
            -lines * lines_per_notch
        } else if let Some(pixels) = pixel_y {
            -pixels / px_per_row.max(1.0)
        } else {
            return 0;
        };
        self.take(context, 0.0, rows).1
    }
}

#[cfg(test)]
mod wheel_tests {
    use super::Wheel;
    #[test]
    fn pixel_deltas_accumulate_instead_of_jumping_a_full_step() {
        let mut wheel = Wheel::default();
        let context = [9, 0, 20, 1, 0];
        // A tiny positive pixel delta (up) does not trigger a full jump.
        assert_eq!(wheel.take_vertical(context, None, Some(2.0), 20.0, 3.0), 0);
        assert_eq!(wheel.take_vertical(context, None, Some(10.0), 20.0, 3.0), 0);
        assert_eq!(wheel.take_vertical(context, None, Some(10.0), 20.0, 3.0), -1);
        // Discrete line notches emit the configured step immediately.
        wheel.clear();
        assert_eq!(wheel.take_vertical(context, Some(-1.0), None, 20.0, 3.0), 3);
        assert_eq!(wheel.take_vertical(context, Some(1.0), None, 20.0, 3.0), -3);
    }
    #[test]
    fn fractional_events_accumulate_and_reverse_without_idle_work() {
        let mut wheel = Wheel::default();
        let context = [1, 2, 20, 10, 0];
        assert_eq!(wheel.take(context, 0.25, -0.5), (0, 0));
        assert_eq!(wheel.take(context, 0.25, -0.5), (0, -1));
        assert_eq!(wheel.take(context, 0.25, 0.5), (0, 0));
        assert_eq!(wheel.take(context, 0.25, 0.5), (1, 1));
    }
    #[test]
    fn coordinate_changes_and_modal_input_cannot_leak_old_fractions() {
        let mut wheel = Wheel::default();
        let context = [1, 2, 20, 10, 0];
        wheel.take(context, 0.75, 0.75);
        assert_eq!(wheel.take([2, 2, 20, 10, 0], 0.5, 0.5), (0, 0));
        wheel.clear();
        assert_eq!(wheel.take(context, 0.5, 0.5), (0, 0));
        assert_eq!(wheel.take(context, f64::NAN, f64::INFINITY), (0, 0));
        assert_eq!(wheel.take(context, 0.5, 0.5), (0, 0));
    }
}
