//! <https://tc39.es/ecma262/#sec-math.random>

use rquickjs_core::{Context, Runtime};

fn draws(ctx: &Context, count: usize) -> Vec<f64> {
    ctx.with(|ctx| {
        (0..count)
            .map(|_| ctx.eval::<f64, _>("Math.random()").unwrap())
            .collect()
    })
}

#[test]
fn the_same_seed_replays_every_context() {
    let rt = Runtime::new().unwrap();
    let first = Context::full(&rt).unwrap();
    let second = Context::full(&rt).unwrap();
    rt.reseed_random(42);
    let first_draws = draws(&first, 4);
    let second_draws = draws(&second, 4);
    rt.reseed_random(42);
    assert_eq!(draws(&first, 4), first_draws);
    assert_eq!(draws(&second, 4), second_draws);
    assert_ne!(first_draws, second_draws);
}

#[test]
fn another_seed_gives_another_sequence() {
    let rt = Runtime::new().unwrap();
    let ctx = Context::full(&rt).unwrap();
    rt.reseed_random(1);
    let one = draws(&ctx, 4);
    rt.reseed_random(2);
    assert_ne!(draws(&ctx, 4), one);
}
