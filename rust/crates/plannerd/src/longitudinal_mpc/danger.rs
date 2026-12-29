//! The solver compares physical gap + lead stopping distance E against
//! factor * S. Add (1 - base) * E / S to protect the same fraction of S - E.
use super::{obstacles::Obstacles, trajectory::stopped_equivalence, PlannerMode};
use crate::lead::Lead;

pub(super) const BASE: f64 = 0.80;
const MAX_MOVING: f64 = 0.90;

pub(super) fn factors(
    mode: PlannerMode,
    enabled: bool,
    lead: &Lead,
    prediction: &[[f64; 2]; 13],
    safe: &[f64; 13],
    physical: &[[f64; 2]; 13],
    obstacles: &Obstacles,
) -> [f64; 13] {
    if mode == PlannerMode::Blended {
        return [1.; 13];
    }
    if !enabled
        || !lead.status
        || !lead.radar
        || lead.radar_track_id < 0
        || !lead.v_lead.is_finite()
        || lead.v_lead <= 0.
        || !lead.v_rel.is_finite()
        || lead.v_rel >= -0.1
    {
        return [BASE; 13];
    }
    // Use measured closing speed even when the ego plan differs from the car.
    let closing = ((-lead.v_rel - 0.1) / 0.7).min(1.);
    std::array::from_fn(|i| {
        let row = &obstacles.rows[i];
        let speed = prediction[i][1];
        let equivalent = stopped_equivalence(speed);
        // No tightening on cutout relief, ties or a different limiting obstacle.
        if row[0] == physical[i][0]
            && row[1..obstacles.columns]
                .iter()
                .all(|&other| row[0] < other)
            && speed > 0.
            && equivalent.is_finite()
            && safe[i] > 0.
            && safe[i].is_finite()
        {
            BASE + closing * ((1. - BASE) * (equivalent / safe[i])).min(MAX_MOVING - BASE)
        } else {
            BASE
        }
    })
}

/// All reserve checks use the factor sent to the solver at that node.
pub(super) fn margins(
    obstacle: [f64; 13],
    distance: [f64; 13],
    safe: [f64; 13],
    parameters: &[[f64; 8]; 13],
) -> [f64; 13] {
    std::array::from_fn(|i| obstacle[i] - distance[i] - parameters[i][5] * safe[i])
}

pub(super) fn predicted_margin(margins: [f64; 13]) -> f64 {
    super::trajectory::numpy_min_iter(
        super::TIMES
            .into_iter()
            .zip(margins)
            .filter(|(time, _)| *time > 0.2 && *time < 3.)
            .map(|(_, margin)| margin),
    )
}

#[cfg(test)]
mod tests {
    use super::super::trajectory::{extrapolate, safe_distance};
    use super::*;

    #[test]
    fn a_signal_taking_priority_later_uses_its_own_factor_in_the_reported_margin() {
        let mut obstacles = Obstacles {
            rows: [[45., 100., 100., 100.]; 13],
            columns: 4,
        };
        obstacles.rows[6][3] = 38.;
        let safe = safe_distance(14., 0.65, 2.4, 6.);
        let f = factors(
            PlannerMode::Acc,
            true,
            &moving(),
            &[[0., 13.]; 13],
            &[safe; 13],
            &[[45., 100.]; 13],
            &obstacles,
        );
        let mut parameters = [[0.; 8]; 13];
        for (p, factor) in parameters.iter_mut().zip(f) {
            p[5] = factor;
        }
        let mut obstacle = [100.; 13];
        obstacle[6] = 20.;
        // These two points are outside the reporting horizon.
        obstacle[1] = 1.;
        obstacle[7] = 2.;
        let result = margins(obstacle, [0.; 13], [safe; 13], &parameters);
        assert_eq!(f[0], MAX_MOVING);
        assert_eq!(f[6], BASE);
        assert_eq!(predicted_margin(result), 20. - BASE * safe);
    }

    fn moving() -> Lead {
        Lead {
            status: true,
            radar: true,
            radar_track_id: 49,
            v_lead: 13.,
            v_rel: -1.,
            ..Lead::default()
        }
    }

    fn run(lead: &Lead, mode: PlannerMode, enabled: bool) -> [f64; 13] {
        let path = extrapolate(14., lead.v_lead, lead.a_lead_k, 0.);
        let safe = safe_distance(14., 0.65, 2.4, 6.);
        let obstacles = Obstacles {
            rows: [[45., 100., 100., 100.]; 13],
            columns: 4,
        };
        factors(
            mode,
            enabled,
            lead,
            &path,
            &[safe; 13],
            &[[45., 100.]; 13],
            &obstacles,
        )
    }

    #[test]
    fn fade_uses_measured_closing_speed_even_with_a_slower_predicted_lead() {
        for (v_rel, expected) in [
            (0.2, 0.8),
            (0., 0.8),
            (-0.1, 0.8),
            (-0.45, 0.85),
            (-0.8, 0.9),
            (-2., 0.9),
            (f64::NAN, 0.8),
        ] {
            let lead = Lead { v_rel, ..moving() };
            assert!(run(&lead, PlannerMode::Acc, true)
                .iter()
                .all(|&f| (f - expected).abs() < 1e-12));
        }
    }

    #[test]
    fn factor_scales_with_stopping_distance_and_clears_at_a_predicted_stop() {
        for speed in [0., 3., 7., 13.] {
            let lead = Lead {
                v_lead: speed,
                ..moving()
            };
            let expected =
                0.9_f64.min(0.8 + 0.2 * speed * speed / 5. / safe_distance(14., 0.65, 2.4, 6.));
            assert!((run(&lead, PlannerMode::Acc, true)[0] - expected).abs() < 1e-12);
        }
        let slowing = Lead {
            v_lead: 2.,
            a_lead_k: -5.,
            ..moving()
        };
        let f = run(&slowing, PlannerMode::Acc, true);
        assert!(f[0] > f[1] && f[1] > BASE);
        assert_eq!(f[3..], [BASE; 10]);
    }

    #[test]
    fn no_factor_survives_target_loss_or_disable_or_a_blended_transition() {
        let mut lead = moving();
        assert_eq!(run(&lead, PlannerMode::Acc, true), [MAX_MOVING; 13]);
        for lost in [
            Lead {
                status: false,
                ..lead
            },
            Lead {
                radar: false,
                ..lead
            },
            Lead {
                radar_track_id: -1,
                ..lead
            },
            Lead {
                v_lead: 0.,
                a_lead_k: 1.,
                ..lead
            },
            Lead {
                v_lead: f64::NAN,
                ..lead
            },
        ] {
            assert_eq!(run(&lost, PlannerMode::Acc, true), [BASE; 13]);
        }
        assert_eq!(run(&lead, PlannerMode::Acc, false), [BASE; 13]);
        lead.status = false;
        assert_eq!(run(&lead, PlannerMode::Blended, true), [1.; 13]);
    }

    #[test]
    fn a_signal_cruise_second_lead_cutout_or_bad_prediction_blocks_only_its_node() {
        let mut obstacles = Obstacles {
            rows: [[45., 100., 100., 100.]; 13],
            columns: 4,
        };
        for i in 1..=3 {
            obstacles.rows[i][i] = 42.;
        }
        obstacles.rows[4][0] += 1.;
        obstacles.rows[5][1] = 45.;
        let mut safe = [50.; 13];
        safe[6] = 0.;
        safe[7] = f64::INFINITY;
        let mut path = [[0., 13.]; 13];
        path[8][1] = f64::NAN;
        path[9][1] = 0.;
        let f = factors(
            PlannerMode::Acc,
            true,
            &moving(),
            &path,
            &safe,
            &[[45., 100.]; 13],
            &obstacles,
        );
        assert_eq!(f[0], MAX_MOVING);
        assert_eq!(f[1..10], [BASE; 9]);
        assert_eq!(f[10..], [MAX_MOVING; 3]);
    }
}
