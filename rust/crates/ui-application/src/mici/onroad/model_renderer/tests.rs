use super::ModelRenderer;
use crate::onroad::model_renderer::fixture::{Drive, Recorder, Rig};
use openpilot_cereal::car_capnp::car_state::GearShifter;
use openpilot_ui_framework::geometry::Rect;

const LEAD: Drive = Drive {
    gear: GearShifter::Drive,
    enabled: false,
    v_ego: 20.,
    t_follow: 1.5,
    desired_distance: 0.,
    personality: openpilot_cereal::log_capnp::LongitudinalPersonality::Standard,
    lead: Some((25., 15.)),
};

fn renderer(rig: &Rig) -> ModelRenderer {
    let mut renderer = ModelRenderer::new(rig.context.clone()).unwrap();
    renderer.widget.rect = Rect {
        x: 0.,
        y: 0.,
        width: 536.,
        height: 240.,
    };
    renderer.set_transform([[268., 250., 0.], [120., 0., 250.], [1., 0., 0.]]);
    renderer
}
/// Whether the lead outline and the car on the left (10 m/s) were drawn.
fn cars(renderer: &mut ModelRenderer) -> (bool, bool) {
    let mut draw = Recorder::default();
    renderer.render_model(&mut draw).unwrap();
    (
        draw.lines.iter().filter(|line| line.2 == 4.).count() == 4,
        draw.texts.iter().any(|text| text == "36"),
    )
}

#[test]
fn other_cars_are_hidden_only_in_park() {
    for enabled in [false, true] {
        for (gear, shown) in [
            (GearShifter::Park, false),
            (GearShifter::Drive, true),
            (GearShifter::Neutral, true),
            (GearShifter::Reverse, true),
        ] {
            let rig = Rig::new(false);
            let mut renderer = renderer(&rig);
            rig.publish(&Drive {
                gear,
                enabled,
                ..LEAD
            });
            assert_eq!(cars(&mut renderer), (shown, shown));
        }
    }
}

#[test]
fn shifting_to_park_hides_them_before_the_next_radar_frame() {
    let rig = Rig::new(false);
    let mut renderer = renderer(&rig);
    let park = Drive {
        gear: GearShifter::Park,
        ..LEAD
    };
    rig.publish(&LEAD);
    assert_eq!(cars(&mut renderer), (true, true));
    rig.publish_car(&park);
    assert_eq!(cars(&mut renderer), (false, false));
    assert!(renderer.lead.is_none() && renderer.radar_items.is_empty());
    rig.publish(&park);
    assert_eq!(cars(&mut renderer), (false, false));
    rig.publish(&LEAD);
    assert_eq!(cars(&mut renderer), (true, true));
}
