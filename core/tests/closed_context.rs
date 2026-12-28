//! A function outlives the last `Context` handle of its realm:
//! <https://tc39.es/ecma262/#sec-code-realms>

use rquickjs_core::{
    class::{JsClass, Readable, Trace, Tracer},
    function::Constructor,
    Class, Context, Ctx, Function, JsLifetime, Object, Persistent, Result, Runtime,
};

struct Item;

unsafe impl<'js> JsLifetime<'js> for Item {
    type Changed<'to> = Item;
}

impl<'js> Trace<'js> for Item {
    fn trace<'a>(&self, _tracer: Tracer<'a, 'js>) {}
}

impl<'js> JsClass<'js> for Item {
    const NAME: &'static str = "Item";

    type Mutable = Readable;

    fn prototype(ctx: &Ctx<'js>) -> Result<Option<Object<'js>>> {
        let prototype = Object::new(ctx.clone())?;
        prototype.set("kind", "item")?;
        Ok(Some(prototype))
    }

    fn constructor(_ctx: &Ctx<'js>) -> Result<Option<Constructor<'js>>> {
        Ok(None)
    }
}

fn make_item(ctx: Ctx<'_>) -> Result<Class<'_, Item>> {
    Class::instance(ctx, Item)
}

#[test]
fn a_function_makes_class_instances_after_its_context_was_dropped() {
    let runtime = Runtime::new().unwrap();
    let closed = Context::full(&runtime).unwrap();
    let open = Context::full(&runtime).unwrap();

    let make = closed.with(|ctx| {
        let make = Function::new(ctx.clone(), make_item).unwrap();
        ctx.globals().set("makeItem", make).unwrap();
        let make: Function = ctx.eval("() => makeItem()").unwrap();
        Persistent::save(&ctx, make)
    });
    drop(closed);
    let reused: Vec<Vec<u8>> = (1..=64).map(|size| vec![0xff; size * 8]).collect();

    let kind: String = open.with(|ctx| {
        ctx.globals()
            .set("make", make.restore(&ctx).unwrap())
            .unwrap();
        ctx.eval("make().kind").unwrap()
    });
    drop(reused);
    assert_eq!(kind, "item");
}
