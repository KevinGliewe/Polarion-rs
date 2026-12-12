//! JSON values to Python values and back.
//!
//! Both directions walk the value on an explicit stack, never recursing on its nesting, and refuse
//! values nested deeper than [`MAX_DEPTH`] containers, so a script cannot exhaust the native stack
//! with a deep value, and nothing either direction builds is deep enough to overflow it when dropped.
//!
//! Python values are read from Monty's arena ([`unstable::graph_parts`]): every child precedes its
//! holder there, so an arena holds no cycle, but a sub-object can be shared. JSON copies a shared
//! sub-object once per reference, so the copies a value expands to beyond its arena are capped
//! ([`MAX_EXPANSION`]).

use base64::Engine as _;
use monty_types::unstable::{self, MontyGraph, MontyNode, NodeId, PushValue as _};
use monty_types::{MontyDate, MontyDateTime, MontyObject, MontyTime, MontyTimeDelta};
use serde_json::{Map, Number, Value};

/// The deepest nesting either direction converts. Below serde_json's own limit (128 levels) by
/// more than the frames wrap a value in (`Reply.outcome.result`, `Start.inputs`), so every value
/// that converts also crosses the pipe.
pub(crate) const MAX_DEPTH: usize = 120;

/// How many bytes ([`cost`]) a Python value's JSON may take beyond one copy of every node of its
/// arena: room for sub-objects referenced more than once (`[s] * 1000` for a long string `s`).
const MAX_EXPANSION: usize = 64 << 20;

/// What Monty puts where a result is nested deeper than its recursion limit.
const DEEPLY_NESTED: &str = "<deeply nested>";

/// Why a value does not convert.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum MapError {
    /// Nested deeper than [`MAX_DEPTH`].
    TooDeep,
    /// A container that contains itself.
    Cycle,
    /// A Python value JSON has no form for, with its type name.
    NotJson(String),
    /// A dict key that is not a string, with its type name.
    NonStringKey(String),
    /// NaN or an infinity.
    NotFinite,
    /// An integer outside what JSON numbers here hold (i64 and u64).
    IntOutOfRange,
    /// Shared sub-objects that would be copied into JSON more than [`MAX_EXPANSION`] allows.
    TooLarge,
}

impl std::fmt::Display for MapError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{self:?}")
    }
}

/// One JSON container being converted: the children still to visit and those already built.
enum ToFrame<'a> {
    Array {
        items: std::slice::Iter<'a, Value>,
        ids: Vec<NodeId>,
    },
    Object {
        entries: serde_json::map::Iter<'a>,
        key: Option<NodeId>,
        pairs: Vec<(NodeId, NodeId)>,
    },
}

/// A JSON value as a Python value: `null` is `None`, booleans, strings and finite numbers are
/// `bool`, `str`, `int` and `float` (an integer above `i64::MAX` a big `int`), arrays are `list`s
/// and objects `dict`s with `str` keys, in their order.
pub(crate) fn to_monty(value: &Value) -> Result<MontyObject, MapError> {
    let mut graph = MontyGraph::new();
    let mut stack: Vec<ToFrame<'_>> = Vec::new();
    // The value to convert next, when the top frame has handed one out.
    let mut next = Some(value);
    loop {
        // A finished container's id, to be attached to the frame below it.
        let built = if let Some(value) = next.take() {
            match value {
                Value::Array(items) => {
                    open(&stack)?;
                    stack.push(ToFrame::Array {
                        items: items.iter(),
                        ids: Vec::with_capacity(items.len()),
                    });
                    None
                }
                Value::Object(entries) => {
                    open(&stack)?;
                    stack.push(ToFrame::Object {
                        entries: entries.iter(),
                        key: None,
                        pairs: Vec::with_capacity(entries.len()),
                    });
                    None
                }
                scalar => Some(push_scalar(&mut graph, scalar)?),
            }
        } else {
            match stack.last_mut() {
                Some(ToFrame::Array { items, ids }) => match items.next() {
                    Some(item) => {
                        next = Some(item);
                        None
                    }
                    None => Some(std::mem::take(ids)).map(|ids| {
                        stack.pop();
                        graph.push(MontyNode::List(ids))
                    }),
                },
                Some(ToFrame::Object {
                    entries,
                    key,
                    pairs,
                }) => match entries.next() {
                    Some((name, item)) => {
                        *key = Some(graph.push(MontyNode::String(name.clone())));
                        next = Some(item);
                        None
                    }
                    None => Some(std::mem::take(pairs)).map(|pairs| {
                        stack.pop();
                        graph.push(MontyNode::Dict(pairs))
                    }),
                },
                None => unreachable!("the loop returns once the outermost value is built"),
            }
        };
        if let Some(id) = built {
            match stack.last_mut() {
                Some(ToFrame::Array { ids, .. }) => ids.push(id),
                Some(ToFrame::Object { key, pairs, .. }) => {
                    pairs.push((key.take().expect("a key is pushed before its value"), id));
                }
                None => {
                    return Ok(unstable::object_from_graph(graph, id)
                        .expect("the root is the last node pushed"));
                }
            }
        }
    }
}

/// Checks that one more container fits under [`MAX_DEPTH`].
fn open<T>(stack: &[T]) -> Result<(), MapError> {
    if stack.len() >= MAX_DEPTH {
        Err(MapError::TooDeep)
    } else {
        Ok(())
    }
}

/// Pushes a JSON scalar's node.
fn push_scalar(graph: &mut MontyGraph, value: &Value) -> Result<NodeId, MapError> {
    let node = match value {
        Value::Null => MontyNode::None,
        Value::Bool(b) => MontyNode::Bool(*b),
        Value::String(s) => MontyNode::String(s.clone()),
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                MontyNode::Int(i)
            } else if let Some(u) = n.as_u64() {
                // Above i64::MAX: a big int.
                return Ok(u.push_into(graph));
            } else {
                match n.as_f64() {
                    Some(f) if f.is_finite() => MontyNode::Float(f),
                    Some(_) => return Err(MapError::NotFinite),
                    None => return Err(MapError::IntOutOfRange),
                }
            }
        }
        Value::Array(_) | Value::Object(_) => unreachable!("containers get a frame"),
    };
    Ok(graph.push(node))
}

/// One Python container being converted: the children still to visit and the JSON built so far.
enum FromFrame<'a> {
    Array {
        items: std::slice::Iter<'a, NodeId>,
        values: Vec<Value>,
    },
    Object {
        entries: std::slice::Iter<'a, (NodeId, NodeId)>,
        key: Option<String>,
        map: Map<String, Value>,
    },
}

/// A Python value as JSON.
///
/// `None`, `bool`, `str`, `int` (within i64 or u64) and finite `float`s map to their JSON
/// counterparts; `list`, `tuple`, `set`, `frozenset` and named tuples become arrays, `dict`s with
/// `str` keys objects in their order, and instances of classes (dataclasses included) objects of
/// the attributes Monty hands out with them. Values JSON has no type for:
///
/// - `bytes`: `{"size": n, "base64": "..."}` (standard alphabet, padded);
/// - `datetime.date`, `datetime.datetime` and `datetime.time`: their ISO 8601 text as Python's
///   `isoformat()` writes it (`2024-05-01`, `2024-05-01T12:30:00.250000+02:00`);
/// - `decimal.Decimal`: its text as `str()` writes it (`"1.20"`, `"NaN"`), which keeps it exact;
/// - `pathlib.Path`: its text;
/// - `datetime.timedelta`: its length in seconds, an integer when it has no microseconds, else a
///   float as `total_seconds()` returns it.
///
/// Everything else (functions, classes, modules, exceptions, `complex`, `timezone`, file objects,
/// ...) is [`MapError::NotJson`]; a container reached again inside itself is [`MapError::Cycle`],
/// and Monty's placeholder for a value nested deeper than its recursion limit [`MapError::TooDeep`].
pub(crate) fn from_monty(object: &MontyObject) -> Result<Value, MapError> {
    let (graph, root) = unstable::graph_parts(object);
    let mut budget = graph
        .nodes()
        .iter()
        .fold(MAX_EXPANSION, |sum, node| sum.saturating_add(cost(node)));
    let mut stack: Vec<FromFrame<'_>> = Vec::new();
    let mut next = Some(root);
    loop {
        let built = if let Some(id) = next.take() {
            let node = graph.node(id);
            budget = budget.checked_sub(cost(node)).ok_or(MapError::TooLarge)?;
            match node {
                MontyNode::List(ids)
                | MontyNode::Tuple(ids)
                | MontyNode::Set(ids)
                | MontyNode::FrozenSet(ids)
                | MontyNode::NamedTuple { values: ids, .. } => {
                    open(&stack)?;
                    stack.push(FromFrame::Array {
                        items: ids.iter(),
                        values: Vec::with_capacity(ids.len()),
                    });
                    None
                }
                MontyNode::Dict(pairs) | MontyNode::ClassInstance { attrs: pairs, .. } => {
                    open(&stack)?;
                    stack.push(FromFrame::Object {
                        entries: pairs.iter(),
                        key: None,
                        map: Map::with_capacity(pairs.len()),
                    });
                    None
                }
                _ => Some(scalar(graph, id)?),
            }
        } else {
            match stack.last_mut() {
                Some(FromFrame::Array { items, values }) => match items.next() {
                    Some(id) => {
                        next = Some(*id);
                        None
                    }
                    None => {
                        let array = Value::Array(std::mem::take(values));
                        stack.pop();
                        Some(array)
                    }
                },
                Some(FromFrame::Object { entries, key, map }) => match entries.next() {
                    Some((name, item)) => {
                        let name = match graph.node(*name) {
                            MontyNode::String(name) => name,
                            _ => {
                                return Err(MapError::NonStringKey(
                                    graph.type_name(*name).to_owned(),
                                ));
                            }
                        };
                        budget = budget.checked_sub(name.len()).ok_or(MapError::TooLarge)?;
                        *key = Some(name.clone());
                        next = Some(*item);
                        None
                    }
                    None => {
                        let object = Value::Object(std::mem::take(map));
                        stack.pop();
                        Some(object)
                    }
                },
                None => unreachable!("the loop returns once the outermost value is built"),
            }
        };
        if let Some(value) = built {
            match stack.last_mut() {
                Some(FromFrame::Array { values, .. }) => values.push(value),
                Some(FromFrame::Object { key, map, .. }) => {
                    map.insert(key.take().expect("a key is read before its value"), value);
                }
                None => return Ok(value),
            }
        }
    }
}

/// About the bytes a node's JSON takes: one [`Value`] plus its text or bytes.
fn cost(node: &MontyNode) -> usize {
    let payload = match node {
        MontyNode::String(s) | MontyNode::Path(s) | MontyNode::Decimal(s) => s.len(),
        // Base64 takes four characters for three bytes.
        MontyNode::Bytes(b) => b.len().div_ceil(3).saturating_mul(4),
        _ => 0,
    };
    payload.saturating_add(size_of::<Value>())
}

/// The JSON of a node that holds no children.
fn scalar(graph: &MontyGraph, id: NodeId) -> Result<Value, MapError> {
    Ok(match graph.node(id) {
        MontyNode::None => Value::Null,
        MontyNode::Bool(b) => Value::Bool(*b),
        MontyNode::Int(i) => Value::from(*i),
        MontyNode::BigInt(i) => match (i64::try_from(i), u64::try_from(i)) {
            (Ok(i), _) => Value::from(i),
            (_, Ok(u)) => Value::from(u),
            _ => return Err(MapError::IntOutOfRange),
        },
        MontyNode::Float(f) => Number::from_f64(*f)
            .map(Value::Number)
            .ok_or(MapError::NotFinite)?,
        MontyNode::String(s) | MontyNode::Path(s) | MontyNode::Decimal(s) => {
            Value::String(s.clone())
        }
        MontyNode::Bytes(bytes) => {
            let mut object = Map::new();
            object.insert("size".to_owned(), Value::from(bytes.len()));
            object.insert(
                "base64".to_owned(),
                Value::String(base64::engine::general_purpose::STANDARD.encode(bytes)),
            );
            Value::Object(object)
        }
        MontyNode::Date(date) => Value::String(iso_date(date)),
        MontyNode::DateTime(datetime) => Value::String(iso_datetime(datetime)),
        MontyNode::Time(time) => Value::String(iso_time(time)),
        MontyNode::TimeDelta(delta) => seconds(delta),
        MontyNode::Cycle(_) => return Err(MapError::Cycle),
        MontyNode::Repr(text) if text == DEEPLY_NESTED => return Err(MapError::TooDeep),
        _ => return Err(MapError::NotJson(graph.type_name(id).to_owned())),
    })
}

/// `YYYY-MM-DD`.
fn iso_date(date: &MontyDate) -> String {
    format!("{:04}-{:02}-{:02}", date.year, date.month, date.day)
}

/// `YYYY-MM-DDTHH:MM:SS[.ffffff][+HH:MM[:SS]]`, as `datetime.isoformat()`.
fn iso_datetime(dt: &MontyDateTime) -> String {
    let date = MontyDate {
        year: dt.year,
        month: dt.month,
        day: dt.day,
    };
    format!(
        "{}T{}{}",
        iso_date(&date),
        clock(dt.hour, dt.minute, dt.second, dt.microsecond),
        dt.offset_seconds.map(offset).unwrap_or_default()
    )
}

/// `HH:MM:SS[.ffffff][+HH:MM[:SS]]`, as `time.isoformat()`.
fn iso_time(time: &MontyTime) -> String {
    format!(
        "{}{}",
        clock(time.hour, time.minute, time.second, time.microsecond),
        time.offset_seconds.map(offset).unwrap_or_default()
    )
}

/// `HH:MM:SS`, with `.ffffff` when there are microseconds.
fn clock(hour: u8, minute: u8, second: u8, microsecond: u32) -> String {
    if microsecond == 0 {
        format!("{hour:02}:{minute:02}:{second:02}")
    } else {
        format!("{hour:02}:{minute:02}:{second:02}.{microsecond:06}")
    }
}

/// A UTC offset as `+HH:MM`, with `:SS` when it has seconds.
fn offset(seconds: i32) -> String {
    let sign = if seconds < 0 { '-' } else { '+' };
    let seconds = seconds.unsigned_abs();
    let (hours, minutes, seconds) = (seconds / 3600, seconds / 60 % 60, seconds % 60);
    if seconds == 0 {
        format!("{sign}{hours:02}:{minutes:02}")
    } else {
        format!("{sign}{hours:02}:{minutes:02}:{seconds:02}")
    }
}

/// A duration in seconds: an integer without microseconds, else a float.
fn seconds(delta: &MontyTimeDelta) -> Value {
    let whole = i64::from(delta.days) * 86_400 + i64::from(delta.seconds);
    if delta.microseconds == 0 {
        Value::from(whole)
    } else {
        // As `total_seconds()`: the microseconds are exact, the division rounds once.
        let micros = i128::from(whole) * 1_000_000 + i128::from(delta.microseconds);
        Number::from_f64(micros as f64 / 1e6).map_or(Value::Null, Value::Number)
    }
}

#[cfg(test)]
mod tests {
    use monty::MontyRun;
    use monty_types::CompileOptions;
    use serde_json::json;

    use super::*;

    /// The result of a Monty script.
    fn run(code: &str) -> MontyObject {
        MontyRun::new(
            code.to_owned(),
            "test.py",
            vec![],
            CompileOptions::default(),
        )
        .unwrap()
        .run_no_limits(vec![])
        .unwrap()
    }

    /// `depth` arrays nested in each other around `1`.
    fn nested_json(depth: usize) -> Value {
        (0..depth).fold(json!(1), |inner, _| Value::Array(vec![inner]))
    }

    /// Takes a deep JSON value apart without recursion; dropping it whole would overflow the stack.
    fn dismantle(value: Value) {
        let mut pending = vec![value];
        while let Some(value) = pending.pop() {
            match value {
                Value::Array(items) => pending.extend(items),
                Value::Object(map) => pending.extend(map.into_iter().map(|(_, v)| v)),
                _ => {}
            }
        }
    }

    /// `depth` lists nested in each other around `1`, built in the arena directly.
    fn nested_monty(depth: usize) -> MontyObject {
        let mut graph = MontyGraph::new();
        let mut id = graph.push(MontyNode::Int(1));
        for _ in 0..depth {
            id = graph.push(MontyNode::List(vec![id]));
        }
        unstable::object_from_graph(graph, id).unwrap()
    }

    #[test]
    fn nested_values_round_trip() {
        let value = json!({
            "z": [1, -2, 3.5, "s", null, true, false, {"inner": {"x": []}}],
            "a": {},
            "m": [[[]]],
            "big": u64::MAX,
            "min": i64::MIN,
            "unicode": "äöü \u{1F600}",
        });
        let object = to_monty(&value).unwrap();
        assert_eq!(object.type_name(), "dict");
        assert_eq!(from_monty(&object).unwrap(), value);
    }

    #[test]
    fn key_order_is_kept() {
        let value = json!({"zeta": 1, "alpha": 2, "mid": 3});
        let back = from_monty(&to_monty(&value).unwrap()).unwrap();
        let keys: Vec<_> = back.as_object().unwrap().keys().cloned().collect();
        assert_eq!(keys, ["zeta", "alpha", "mid"]);
        // And a dict built by the script keeps its insertion order too.
        let back = from_monty(&run("d = {}\nd['b'] = 1\nd['a'] = 2\nd['c'] = 3\nd")).unwrap();
        let keys: Vec<_> = back.as_object().unwrap().keys().cloned().collect();
        assert_eq!(keys, ["b", "a", "c"]);
    }

    #[test]
    fn script_values_are_json() {
        assert_eq!(
            from_monty(&run("[1, 'a', None, True, 2.5, (1, 2), {'k': [3]}]")).unwrap(),
            json!([1, "a", null, true, 2.5, [1, 2], {"k": [3]}])
        );
        assert_eq!(from_monty(&run("frozenset([7])")).unwrap(), json!([7]));
        assert_eq!(from_monty(&run("{7}")).unwrap(), json!([7]));
    }

    #[test]
    fn json_values_are_python_values() {
        let object = to_monty(&json!({"a": [1, 2.5, "x", null, true]})).unwrap();
        assert_eq!(
            object,
            MontyObject::dict([(
                MontyObject::string("a"),
                MontyObject::list([
                    MontyObject::int(1),
                    MontyObject::float(2.5),
                    MontyObject::string("x"),
                    MontyObject::none(),
                    MontyObject::bool(true),
                ])
            )])
        );
        assert_eq!(
            to_monty(&json!(u64::MAX)).unwrap().py_repr(),
            "18446744073709551615"
        );
    }

    #[test]
    fn depth_is_capped_at_max_depth_both_ways() {
        assert!(to_monty(&nested_json(MAX_DEPTH)).is_ok());
        assert_eq!(
            to_monty(&nested_json(MAX_DEPTH + 1)),
            Err(MapError::TooDeep)
        );
        assert_eq!(
            from_monty(&nested_monty(MAX_DEPTH)).unwrap(),
            nested_json(MAX_DEPTH)
        );
        assert_eq!(
            from_monty(&nested_monty(MAX_DEPTH + 1)),
            Err(MapError::TooDeep)
        );
        // Dicts count as much as lists.
        let deep = (0..=MAX_DEPTH).fold(json!(1), |inner, _| json!({ "k": inner }));
        assert_eq!(to_monty(&deep), Err(MapError::TooDeep));
    }

    /// Runs on the default test thread's stack: a recursive walk would overflow it.
    #[test]
    fn very_deep_values_are_refused_without_recursion() {
        let deep = nested_json(100_000);
        assert_eq!(to_monty(&deep), Err(MapError::TooDeep));
        dismantle(deep);
        assert_eq!(from_monty(&nested_monty(100_000)), Err(MapError::TooDeep));
    }

    /// Monty's own export of a result recurses up to its recursion limit (1000 by default), where
    /// it puts a `<deeply nested>` placeholder; that needs more stack than a test thread has.
    #[test]
    fn deep_script_results_are_refused() {
        std::thread::Builder::new()
            .stack_size(64 << 20)
            .spawn(|| {
                let deep = run("x = []\nfor _ in range(100000):\n    x = [x]\nx");
                assert_eq!(from_monty(&deep), Err(MapError::TooDeep));
                let placeholder = MontyObject::list([unstable::object_from_node(MontyNode::Repr(
                    DEEPLY_NESTED.to_owned(),
                ))]);
                assert_eq!(from_monty(&placeholder), Err(MapError::TooDeep));
            })
            .unwrap()
            .join()
            .unwrap();
    }

    #[test]
    fn cycles_are_refused() {
        assert_eq!(
            from_monty(&run("x = []\nx.append(x)\nx")),
            Err(MapError::Cycle)
        );
        assert_eq!(
            from_monty(&run("d = {}\nd['self'] = d\nd")),
            Err(MapError::Cycle)
        );
        assert_eq!(
            from_monty(&MontyObject::list([MontyObject::cycle("[...]")])),
            Err(MapError::Cycle)
        );
    }

    #[test]
    fn shared_values_are_copied_within_a_budget() {
        assert_eq!(
            from_monty(&run("x = [1]\n[x, x]")).unwrap(),
            json!([[1], [1]])
        );
        // 2^100 copies of one list.
        let doubling = run("x = [1]\nfor _ in range(100):\n    x = [x, x]\nx");
        assert_eq!(from_monty(&doubling), Err(MapError::TooLarge));
        // A long string referenced a thousand times.
        let strings = run("s = 'a' * 1000000\n[s] * 1000");
        assert_eq!(from_monty(&strings), Err(MapError::TooLarge));
    }

    #[test]
    fn non_finite_floats_are_refused() {
        assert_eq!(from_monty(&run("float('nan')")), Err(MapError::NotFinite));
        assert_eq!(from_monty(&run("[float('inf')]")), Err(MapError::NotFinite));
        assert_eq!(from_monty(&run("-float('inf')")), Err(MapError::NotFinite));
    }

    #[test]
    fn big_ints_within_u64_are_numbers() {
        assert_eq!(from_monty(&run("2**64 - 1")).unwrap(), json!(u64::MAX));
        assert_eq!(from_monty(&run("-2**63")).unwrap(), json!(i64::MIN));
        assert_eq!(from_monty(&run("2**64")), Err(MapError::IntOutOfRange));
        assert_eq!(from_monty(&run("-2**63 - 1")), Err(MapError::IntOutOfRange));
        assert_eq!(from_monty(&run("10**1000")), Err(MapError::IntOutOfRange));
    }

    #[test]
    fn dict_keys_must_be_strings() {
        assert_eq!(
            from_monty(&run("{1: 2}")),
            Err(MapError::NonStringKey("int".to_owned()))
        );
        assert_eq!(
            from_monty(&run("{(1, 2): 2}")),
            Err(MapError::NonStringKey("tuple".to_owned()))
        );
        assert_eq!(
            from_monty(&run("[{'a': {None: 1}}]")),
            Err(MapError::NonStringKey("NoneType".to_owned()))
        );
    }

    #[test]
    fn bytes_are_size_and_base64() {
        assert_eq!(
            from_monty(&run("b'hello'")).unwrap(),
            json!({"size": 5, "base64": "aGVsbG8="})
        );
        assert_eq!(
            from_monty(&run("b''")).unwrap(),
            json!({"size": 0, "base64": ""})
        );
    }

    #[test]
    fn dates_times_decimals_and_paths_are_text() {
        assert_eq!(
            from_monty(&run("import datetime\ndatetime.date(2024, 5, 1)")).unwrap(),
            json!("2024-05-01")
        );
        assert_eq!(
            from_monty(&run(
                "import datetime\ndatetime.datetime(2024, 5, 1, 12, 30)"
            ))
            .unwrap(),
            json!("2024-05-01T12:30:00")
        );
        assert_eq!(
            from_monty(&run("import datetime\n\
                 tz = datetime.timezone(datetime.timedelta(hours=-2, minutes=-30))\n\
                 datetime.datetime(2024, 5, 1, 12, 30, 5, 250000, tzinfo=tz)"))
            .unwrap(),
            json!("2024-05-01T12:30:05.250000-02:30")
        );
        assert_eq!(
            from_monty(&run("import datetime\ndatetime.time(7, 5, 3, 12)")).unwrap(),
            json!("07:05:03.000012")
        );
        assert_eq!(
            from_monty(&run(
                "import datetime\ndatetime.timedelta(days=1, seconds=5)"
            ))
            .unwrap(),
            json!(86_405)
        );
        assert_eq!(
            from_monty(&run(
                "import datetime\ndatetime.timedelta(seconds=-1, microseconds=500000)"
            ))
            .unwrap(),
            json!(-0.5)
        );
        assert_eq!(
            from_monty(&run("from decimal import Decimal\nDecimal('1.20')")).unwrap(),
            json!("1.20")
        );
        assert_eq!(
            from_monty(&run("from pathlib import Path\nPath('/a') / 'b.txt'")).unwrap(),
            json!("/a/b.txt")
        );
    }

    #[test]
    fn dataclasses_are_objects_of_their_fields() {
        let code = "from dataclasses import dataclass\n\
                    @dataclass\n\
                    class Point:\n    x: int\n    y: list\n\
                    Point(1, [2, 'z'])";
        assert_eq!(
            from_monty(&run(code)).unwrap(),
            json!({"x": 1, "y": [2, "z"]})
        );
    }

    #[test]
    fn values_without_json_form_are_named() {
        let not_json = |code: &str| match from_monty(&run(code)) {
            Err(MapError::NotJson(name)) => name,
            other => panic!("{code}: {other:?}"),
        };
        assert_eq!(not_json("1j"), "complex");
        assert_eq!(not_json("len"), "builtin_function_or_method");
        assert_eq!(not_json("int"), "type");
        assert_eq!(not_json("ValueError('x')"), "Exception");
        assert_eq!(not_json("[...]"), "ellipsis");
        not_json("def f():\n    pass\nf");
        not_json("import math\nmath");
        not_json("class C:\n    pass\nC");
    }
}
