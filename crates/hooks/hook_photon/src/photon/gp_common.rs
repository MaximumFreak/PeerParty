//! Shared envelope framing for GpBinary v1.6 (`gp16`) and v1.8 (`gp18`), parameterized
//! by `GpCodec` so scalar/varint value encodings stay separate.

use super::value::*;

pub(crate) trait GpCodec {
    const NULL_CODE: u8;
    const STR_CODE: u8;

    fn write_typed(w: &mut Vec<u8>, v: &Value, depth: usize) -> R<()>;
    fn read_typed(r: &mut Rd, depth: usize) -> R<Value>;
    fn write_count(w: &mut Vec<u8>, n: usize) -> R<()>;
    fn read_count(r: &mut Rd) -> R<usize>;
    fn write_param_count(w: &mut Vec<u8>, n: usize) -> R<()>;
    fn read_param_count(r: &mut Rd) -> R<usize>;
    fn write_i16(w: &mut Vec<u8>, v: i16);
    fn read_i16(r: &mut Rd) -> R<i16>;
    fn write_str(w: &mut Vec<u8>, s: &str) -> R<()>;
}

pub(crate) fn cap(n: usize, r: &Rd) -> usize {
    n.min(r.left())
}

pub(crate) fn read_str<C: GpCodec>(r: &mut Rd) -> R<String> {
    let n = C::read_count(r)?;
    std::str::from_utf8(r.take(n)?)
        .map(str::to_owned)
        .map_err(|_| "string isn't UTF-8")
}

pub(crate) fn write_table<C: GpCodec>(w: &mut Vec<u8>, t: &Table, depth: usize) -> R<()> {
    C::write_count(w, t.len())?;
    for (k, v) in t {
        C::write_typed(w, k, depth + 1)?;
        C::write_typed(w, v, depth + 1)?;
    }
    Ok(())
}

pub(crate) fn read_table<C: GpCodec>(r: &mut Rd, depth: usize) -> R<Table> {
    let n = C::read_count(r)?;
    let mut t = TableIn::with_capacity(cap(n, r));
    for _ in 0..n {
        let k = C::read_typed(r, depth + 1)?;
        let v = C::read_typed(r, depth + 1)?;
        // The client drops null keys too.
        if !k.is_null() {
            t.set(k, v)?;
        }
    }
    Ok(t.done())
}

pub(crate) fn write_params_at<C: GpCodec>(w: &mut Vec<u8>, p: &Params, depth: usize) -> R<()> {
    C::write_param_count(w, p.len())?;
    for (k, v) in p {
        w.push(*k);
        C::write_typed(w, v, depth)?;
    }
    Ok(())
}

/// A message's parameters, `depth` values down. A request, response or event can sit
/// inside a value, so its parameters count towards the same limit as any other nesting.
pub(crate) fn read_params_at<C: GpCodec>(r: &mut Rd, depth: usize) -> R<Params> {
    let n = C::read_param_count(r)?;
    let mut p = Vec::with_capacity(cap(n, r));
    for _ in 0..n {
        let k = r.u8()?;
        let v = C::read_typed(r, depth)?;
        set_param(&mut p, k, v);
    }
    Ok(p)
}

fn write_debug<C: GpCodec>(w: &mut Vec<u8>, d: Option<&str>) -> R<()> {
    match d {
        Some(s) if !s.is_empty() => {
            w.push(C::STR_CODE);
            C::write_str(w, s)
        }
        _ => {
            w.push(C::NULL_CODE);
            Ok(())
        }
    }
}

pub(crate) fn write_response_at<C: GpCodec>(w: &mut Vec<u8>, r: &Response, depth: usize) -> R<()> {
    if depth > MAX_DEPTH {
        return Err("value nested too deep");
    }
    w.push(r.code);
    C::write_i16(w, r.ret);
    write_debug::<C>(w, r.debug.as_deref())?;
    write_params_at::<C>(w, &r.params, depth)
}

pub(crate) fn read_response_at<C: GpCodec>(r: &mut Rd, depth: usize) -> R<Response> {
    let code = r.u8()?;
    let ret = C::read_i16(r)?;
    let debug = match C::read_typed(r, depth)? {
        Value::Str(s) => Some(s),
        _ => None,
    };
    Ok(Response {
        code,
        ret,
        debug,
        params: read_params_at::<C>(r, depth)?,
    })
}

pub(crate) fn write_disconnect_body<C: GpCodec>(w: &mut Vec<u8>, d: &Response) -> R<()> {
    C::write_i16(w, d.ret);
    write_debug::<C>(w, d.debug.as_deref())?;
    write_params_at::<C>(w, &d.params, 1)
}

pub(crate) fn read_disconnect_body<C: GpCodec>(r: &mut Rd) -> R<Response> {
    let ret = C::read_i16(r)?;
    let debug = match C::read_typed(r, 1)? {
        Value::Str(s) => Some(s),
        _ => None,
    };
    Ok(Response {
        code: 0,
        ret,
        debug,
        params: read_params_at::<C>(r, 1)?,
    })
}

macro_rules! gp_public_api {
    ($codec:ty) => {
        pub fn write_value(w: &mut Vec<u8>, v: &Value) -> R<()> {
            <$codec as $crate::photon::gp_common::GpCodec>::write_typed(w, v, 0)
        }
        pub fn read_value(r: &mut Rd) -> R<Value> {
            <$codec as $crate::photon::gp_common::GpCodec>::read_typed(r, 0)
        }
        pub fn write_params(w: &mut Vec<u8>, p: &Params) -> R<()> {
            $crate::photon::gp_common::write_params_at::<$codec>(w, p, 1)
        }
        pub fn read_params(r: &mut Rd) -> R<Params> {
            $crate::photon::gp_common::read_params_at::<$codec>(r, 1)
        }
        pub fn write_response_body(w: &mut Vec<u8>, r: &Response) -> R<()> {
            $crate::photon::gp_common::write_response_at::<$codec>(w, r, 1)
        }
        pub fn read_response_body(r: &mut Rd) -> R<Response> {
            $crate::photon::gp_common::read_response_at::<$codec>(r, 1)
        }
        pub fn write_disconnect_body(w: &mut Vec<u8>, d: &Response) -> R<()> {
            $crate::photon::gp_common::write_disconnect_body::<$codec>(w, d)
        }
        pub fn read_disconnect_body(r: &mut Rd) -> R<Response> {
            $crate::photon::gp_common::read_disconnect_body::<$codec>(r)
        }
    };
}
pub(crate) use gp_public_api;

#[cfg(test)]
pub(crate) fn test_nested_messages<C: GpCodec>(
    request: u8,
    event: u8,
    response: u8,
    null: u8,
    one_param: &'static [u8],
) {
    let level = move |outer: u8| {
        let mut v = vec![outer, 1];
        if outer == response {
            v.extend_from_slice(&[0, 0, null]);
        }
        v.extend_from_slice(one_param);
        v
    };
    std::thread::Builder::new()
        .stack_size(512 * 1024)
        .spawn(move || {
            for outer in [request, event, response] {
                let nested = |levels: usize| {
                    let mut b = Vec::new();
                    for _ in 0..levels {
                        b.extend_from_slice(&level(outer));
                    }
                    b.push(null);
                    b
                };
                assert!(C::read_typed(&mut Rd::new(&nested(MAX_DEPTH - 1)), 0).is_ok());
                for levels in [MAX_DEPTH + 2, 3000, 100_000] {
                    assert_eq!(
                        C::read_typed(&mut Rd::new(&nested(levels)), 0),
                        Err("value nested too deep")
                    );
                    let mut params = one_param.to_vec();
                    params.extend_from_slice(&nested(levels));
                    assert_eq!(
                        read_params_at::<C>(&mut Rd::new(&params), 1),
                        Err("value nested too deep")
                    );
                }
                let build = |levels: usize, mut v: Value| {
                    for _ in 0..levels {
                        let params = vec![(9, v)];
                        v = if outer == request {
                            Value::Request(Box::new(Request { code: 1, params }))
                        } else if outer == event {
                            Value::Event(Box::new(EventMsg { code: 1, params }))
                        } else {
                            Value::Response(Box::new(Response {
                                code: 1,
                                ret: 0,
                                debug: None,
                                params,
                            }))
                        };
                    }
                    v
                };
                assert!(
                    C::write_typed(&mut Vec::new(), &build(MAX_DEPTH - 1, Value::Null), 0).is_ok()
                );
                let deep = build(MAX_DEPTH + 2, Value::Null);
                assert_eq!(
                    C::write_typed(&mut Vec::new(), &deep, 0),
                    Err("value nested too deep")
                );
                assert_eq!(
                    write_params_at::<C>(&mut Vec::new(), &vec![(9, deep)], 1),
                    Err("value nested too deep")
                );
                if outer == response {
                    let empty_leaf = Value::Response(Box::new(Response {
                        code: 1,
                        ret: 0,
                        debug: None,
                        params: vec![],
                    }));
                    assert_eq!(
                        C::write_typed(&mut Vec::new(), &build(MAX_DEPTH, empty_leaf), 0),
                        Err("value nested too deep")
                    );
                }
            }
        })
        .unwrap()
        .join()
        .unwrap();
}
