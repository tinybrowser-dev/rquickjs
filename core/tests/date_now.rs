//! <https://tc39.es/ecma262/#sec-date.now>

use rquickjs_core::{Context, Runtime};

#[test]
fn date_now_handler_drives_date() {
    let rt = Runtime::new().unwrap();
    rt.set_date_now_handler(Some(Box::new(|| 1_000)));
    let ctx = Context::full(&rt).unwrap();
    ctx.with(|ctx| {
        assert_eq!(ctx.eval::<i64, _>("Date.now()").unwrap(), 1_000);
        assert_eq!(ctx.eval::<i64, _>("new Date().getTime()").unwrap(), 1_000);
        assert_eq!(ctx.eval::<i64, _>("new Date(0).getTime()").unwrap(), 0);
    });
}

#[test]
fn date_is_unreplaced_by_the_handler() {
    let rt = Runtime::new().unwrap();
    rt.set_date_now_handler(Some(Box::new(|| 1_000)));
    let ctx = Context::full(&rt).unwrap();
    ctx.with(|ctx| {
        assert_eq!(
            ctx.eval::<bool, _>("Date.prototype.constructor === Date")
                .unwrap(),
            true
        );
        assert_eq!(
            ctx.eval::<String, _>("Date.now.name").unwrap(),
            "now".to_owned()
        );
    });
}
