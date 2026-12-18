//! Адрес поля и проверка текста у курсора через шину доступности AT-SPI.

use std::pin::Pin;
use std::sync::mpsc::{self, Receiver, SyncSender, TryRecvError};
use std::sync::{Arc, Mutex, OnceLock};
use std::task::{Context, Poll, Wake, Waker};
use std::thread::{self, Thread};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use zbus::blocking::{Connection, MessageIterator, connection::Builder};
use zbus::export::futures_core::Stream;
use zbus::message::{Message, Type};
use zbus::names::OwnedUniqueName;
use zbus::zvariant::{DynamicDeserialize, DynamicType, OwnedObjectPath, OwnedValue};
use zbus::{MatchRule, MessageStream};

const ROOT: &str = "/org/a11y/atspi/accessible/root";
const REGISTRY: &str = "org.a11y.atspi.Registry";
const ACCESSIBLE: &str = "org.a11y.atspi.Accessible";
const TEXT: &str = "org.a11y.atspi.Text";
const PROPERTIES: &str = "org.freedesktop.DBus.Properties";
const FOCUS_EVENT: &str = "org.a11y.atspi.Event.Object";
const QUERY_TIME: Duration = Duration::from_millis(65);
const CALL_TIME: Duration = Duration::from_millis(45);
const BACKGROUND_TIME: Duration = Duration::from_millis(150);
const FOCUS_SETTLE: Duration = Duration::from_millis(10);
const RETRY: Duration = Duration::from_secs(2);
const MAX_NODES: usize = 192;
const MAX_PARENTS: usize = 24;
const MAX_EVENTS: usize = 64;
const MAX_REPLY: usize = 64 * 1024;
const MAX_WORD: usize = 256;
/// Не считываем документы целиком: восстановление слова возможно только
/// там, где можно проверить уникальность, ничего не запоминая о поле.
const MAX_FIELD_CHARS: i32 = 4096;

const ACTIVE: u64 = 1 << 1;
const DEFUNCT: u64 = 1 << 6;
const EDITABLE: u64 = 1 << 7;
const ENABLED: u64 = 1 << 8;
const FOCUSED: u64 = 1 << 12;
const SENSITIVE: u64 = 1 << 24;
const SHOWING: u64 = 1 << 25;
const STALE: u64 = 1 << 27;
const READ_ONLY: u64 = 1 << 43;

const ROLE_INVALID: u32 = 0;
const ROLE_DIALOG: u32 = 16;
const ROLE_FILLER: u32 = 20;
const ROLE_FRAME: u32 = 23;
const ROLE_LIST: u32 = 31;
const ROLE_PASSWORD_TEXT: u32 = 40;
const ROLE_UNKNOWN: u32 = 67;
const ROLE_WINDOW: u32 = 69;

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, zbus::zvariant::Type)]
struct Object(OwnedUniqueName, OwnedObjectPath);

struct Field {
    object: Object,
    window: Object,
    key: String,
}

struct Query {
    expected: Option<Expected>,
    deadline: Instant,
    reply: SyncSender<Option<String>>,
}

struct Expected {
    key: String,
    text: String,
    length: i32,
    require_boundary: bool,
}

struct Worker {
    tx: SyncSender<Query>,
    thread: Thread,
    cached: Arc<Mutex<Option<String>>>,
}

static WORKER: OnceLock<Option<Worker>> = OnceLock::new();

pub(crate) fn warm_word_focus() {
    worker();
}

pub(crate) fn word_focus_cached() -> Option<String> {
    worker()?.cached.try_lock().ok()?.clone()
}

pub(crate) fn word_focus() -> Option<String> {
    query(None)
}

pub(crate) fn word_matches(focus: &str, expected: &str) -> bool {
    query_text(focus, expected, true)
}

pub(crate) fn word_suffix_matches(focus: &str, expected: &str) -> bool {
    query_text(focus, expected, false)
}

fn query_text(focus: &str, expected: &str, require_boundary: bool) -> bool {
    let Some(length) = text_length(expected, require_boundary) else {
        return false;
    };
    query(Some(Expected {
        key: focus.to_owned(),
        text: expected.to_owned(),
        length,
        require_boundary,
    }))
    .is_some()
}

fn worker() -> Option<&'static Worker> {
    WORKER
        .get_or_init(|| {
            let (tx, rx) = mpsc::sync_channel(1);
            let cached = Arc::new(Mutex::new(None));
            let slot = Arc::clone(&cached);
            let thread = thread::Builder::new()
                .name("word-focus".into())
                .spawn(move || run(rx, &slot))
                .ok()?;
            Some(Worker {
                tx,
                thread: thread.thread().clone(),
                cached,
            })
        })
        .as_ref()
}

fn query(expected: Option<Expected>) -> Option<String> {
    let worker = worker()?;
    let (reply, result) = mpsc::sync_channel(1);
    let deadline = Instant::now() + QUERY_TIME;
    worker
        .tx
        .try_send(Query {
            expected,
            deadline,
            reply,
        })
        .ok()?;
    worker.thread.unpark();
    result
        .recv_timeout(deadline.saturating_duration_since(Instant::now()))
        .ok()
        .flatten()
}

struct WakeWorker(Thread);

impl Wake for WakeWorker {
    fn wake(self: Arc<Self>) {
        self.0.unpark();
    }
}

fn run(rx: Receiver<Query>, cached: &Mutex<Option<String>>) {
    let waker = Waker::from(Arc::new(WakeWorker(thread::current())));
    let mut context = Context::from_waker(&waker);
    let mut client = Client::connect();
    let mut reconnect = Instant::now() + RETRY;

    if let Some(client) = &mut client {
        client.discover(cached, &mut context);
    }
    loop {
        if let Some(bus) = &mut client {
            match bus.events(&mut context) {
                Some(true) => publish(cached, None),
                Some(false) => {}
                None => {
                    publish(cached, None);
                    client = None;
                }
            }
        }
        let query = match rx.try_recv() {
            Ok(query) => query,
            Err(TryRecvError::Empty) => {
                if let Some(client) = &mut client
                    && let Some(refresh_at) = client.refresh_at
                {
                    let remaining = refresh_at.saturating_duration_since(Instant::now());
                    if remaining.is_zero() {
                        client.refresh(cached, &mut context);
                    } else {
                        thread::park_timeout(remaining);
                    }
                } else {
                    thread::park();
                }
                continue;
            }
            Err(TryRecvError::Disconnected) => return,
        };
        let result = if Instant::now() < query.deadline {
            client
                .as_mut()
                .and_then(|client| client.answer(&query, cached, &mut context))
        } else {
            None
        };
        let _ = query.reply.try_send(result);

        if client.is_none() && Instant::now() >= reconnect {
            client = Client::connect();
            reconnect = Instant::now() + RETRY;
        }
        if let Some(client) = &mut client
            && client.focus.is_none()
        {
            client.discover(cached, &mut context);
        }
    }
}

fn publish(cached: &Mutex<Option<String>>, value: Option<String>) {
    if let Ok(mut slot) = cached.lock() {
        *slot = value;
    }
}

struct Client {
    conn: Connection,
    events: MessageStream,
    focus: Option<Object>,
    next_scan: Instant,
    refresh_at: Option<Instant>,
}

impl Client {
    fn connect() -> Option<Self> {
        let session = Builder::session()
            .ok()?
            .method_timeout(BACKGROUND_TIME)
            .build()
            .ok()?;
        let address: String = session
            .call_method(
                Some("org.a11y.Bus"),
                "/org/a11y/bus",
                Some("org.a11y.Bus"),
                "GetAddress",
                &(),
            )
            .ok()?
            .body()
            .deserialize()
            .ok()?;
        let conn = Builder::address(address.as_str())
            .ok()?
            .method_timeout(CALL_TIME)
            .build()
            .ok()?;
        let rule = MatchRule::builder()
            .msg_type(Type::Signal)
            .interface(FOCUS_EVENT)
            .ok()?
            .member("StateChanged")
            .ok()?
            .add_arg("focused")
            .ok()?
            .build();
        let events = MessageIterator::for_match_rule(rule, &conn, Some(MAX_EVENTS))
            .ok()?
            .into_inner();
        conn.call_method(
            Some(REGISTRY),
            "/org/a11y/atspi/registry",
            Some(REGISTRY),
            "RegisterEvent",
            // Старые и новые registryd принимают регистрацию без свойств.
            &("Object:StateChanged:Focused",),
        )
        .ok()?;
        Some(Self {
            conn,
            events,
            focus: None,
            next_scan: Instant::now(),
            refresh_at: None,
        })
    }

    /// Применяет изменения в порядке прибытия. Повторный сигнал того же поля
    /// не инвалидирует снимок. При переполнении не используем старый адрес.
    fn events(&mut self, context: &mut Context<'_>) -> Option<bool> {
        let mut changed = false;
        for _ in 0..=MAX_EVENTS {
            match Pin::new(&mut self.events).poll_next(context) {
                Poll::Pending => return Some(changed),
                Poll::Ready(Some(Ok(message))) => changed |= self.apply_event(&message)?,
                Poll::Ready(_) => return None,
            }
        }
        None
    }

    fn apply_event(&mut self, message: &Message) -> Option<bool> {
        // Первые три поля одинаковы в старых и новых версиях AT-SPI.
        let body = message.body();
        let (kind, focused, _): (&str, i32, i32) = body.deserialize_unchecked().ok()?;
        let header = message.header();
        let object = Object(
            header.sender()?.to_owned().into(),
            header.path()?.to_owned().into(),
        );
        let changed = match (kind, focused) {
            ("focused", 1) => {
                // GTK может послать событие раньше, чем GetState увидит новый
                // фокус. Запрос движка всё ещё можно обработать сразу.
                self.refresh_at = Some(Instant::now() + FOCUS_SETTLE);
                let changed = self.focus.as_ref() != Some(&object);
                self.focus = Some(object);
                changed
            }
            ("focused", 0) if self.focus.as_ref() == Some(&object) => {
                self.focus = None;
                self.refresh_at = None;
                true
            }
            _ => false,
        };
        Some(changed)
    }

    fn probe(&self, deadline: Instant) -> Probe<'_> {
        Probe {
            conn: &self.conn,
            deadline,
        }
    }

    fn discover(&mut self, cached: &Mutex<Option<String>>, context: &mut Context<'_>) {
        let now = Instant::now();
        if now >= self.next_scan {
            self.next_scan = now + RETRY;
            let found = self.probe(now + BACKGROUND_TIME).scan();
            if self.events(context) == Some(false) {
                self.focus = found;
            }
            self.refresh(cached, context);
        }
    }

    fn refresh(&mut self, cached: &Mutex<Option<String>>, context: &mut Context<'_>) {
        self.refresh_at = None;
        let field = self
            .focus
            .as_ref()
            .and_then(|object| self.probe(Instant::now() + BACKGROUND_TIME).field(object));
        self.publish_if_current(cached, context, field);
    }

    fn publish_if_current(
        &mut self,
        cached: &Mutex<Option<String>>,
        context: &mut Context<'_>,
        field: Option<Field>,
    ) -> Option<String> {
        let key = if self.events(context) == Some(false) {
            field.map(|field| {
                self.refresh_at = None;
                field.key
            })
        } else {
            // До следующей проверки снимок остаётся пустым, если проверка
            // сама пересеклась с новой сменой фокуса.
            None
        };
        publish(cached, key.clone());
        key
    }

    fn answer(
        &mut self,
        query: &Query,
        cached: &Mutex<Option<String>>,
        context: &mut Context<'_>,
    ) -> Option<String> {
        let focus = self.focus.clone();
        let mut field = focus
            .as_ref()
            .and_then(|object| self.probe(query.deadline).field(object));
        if field.is_none()
            && let Some(object) = &focus
            && let Some(delay) = focus_retry_delay(Instant::now(), self.refresh_at, query.deadline)
        {
            // Некоторые приложения сообщают о новом объекте раньше, чем
            // выставляют ему состояние фокуса. Не ждём дольше запроса и
            // проверяем только тот же объект, если фокус снова не менялся.
            thread::sleep(delay);
            if self.events(context) != Some(false) {
                publish(cached, None);
                return None;
            }
            field = self.probe(query.deadline).field(object);
        }
        let matches = query.expected.as_ref().is_none_or(|expected| {
            field
                .as_ref()
                .filter(|field| field.key == expected.key)
                .is_some_and(|field| {
                    self.probe(query.deadline).matches(field, expected) == Some(true)
                })
        });
        let key = self.publish_if_current(cached, context, field);
        matches.then_some(key).flatten()
    }
}

fn focus_retry_delay(now: Instant, settle: Option<Instant>, deadline: Instant) -> Option<Duration> {
    let settle = settle?;
    (now < settle && settle < deadline).then(|| settle - now)
}

struct Probe<'a> {
    conn: &'a Connection,
    deadline: Instant,
}

impl Probe<'_> {
    fn call<R>(
        &self,
        name: &str,
        path: &str,
        interface: &str,
        method: &str,
        input: &(impl Serialize + DynamicType),
    ) -> Option<R>
    where
        R: for<'de> DynamicDeserialize<'de>,
    {
        if Instant::now() >= self.deadline {
            return None;
        }
        let message = self
            .conn
            .call_method(Some(name), path, Some(interface), method, input)
            .ok()?;
        let body = message.body();
        if Instant::now() >= self.deadline || body.len() > MAX_REPLY {
            return None;
        }
        body.deserialize().ok()
    }

    fn read<R>(
        &self,
        object: &Object,
        interface: &str,
        method: &str,
        input: &(impl Serialize + DynamicType),
    ) -> Option<R>
    where
        R: for<'de> DynamicDeserialize<'de>,
    {
        self.call(
            object.0.as_str(),
            object.1.as_str(),
            interface,
            method,
            input,
        )
    }

    fn property<R: TryFrom<OwnedValue>>(
        &self,
        object: &Object,
        interface: &str,
        name: &str,
    ) -> Option<R> {
        R::try_from(self.read::<OwnedValue>(object, PROPERTIES, "Get", &(interface, name))?).ok()
    }

    fn role(&self, object: &Object) -> Option<u32> {
        self.read(object, ACCESSIBLE, "GetRole", &())
    }

    fn state(&self, object: &Object) -> Option<u64> {
        let states: Vec<u32> = self.read(object, ACCESSIBLE, "GetState", &())?;
        let [lo, hi] = states.as_slice() else {
            return None;
        };
        Some(u64::from(*lo) | (u64::from(*hi) << 32))
    }

    fn active(&self, object: &Object) -> Option<bool> {
        let state = self.state(object)?;
        Some(state & (ACTIVE | SHOWING) == ACTIVE | SHOWING && state & (DEFUNCT | STALE) == 0)
    }

    fn editable(&self, object: &Object) -> Option<bool> {
        let state = self.state(object)?;
        let required = FOCUSED | EDITABLE | ENABLED | SENSITIVE | SHOWING;
        Some(
            state & required == required
                && state & (DEFUNCT | STALE | READ_ONLY) == 0
                && !matches!(
                    self.role(object)?,
                    ROLE_INVALID | ROLE_UNKNOWN | ROLE_PASSWORD_TEXT
                ),
        )
    }

    fn field(&self, object: &Object) -> Option<Field> {
        if !self.editable(object)? {
            return None;
        }
        let window = self.window(object)?;
        if !self.active(&window)? {
            return None;
        }
        Some(Field {
            object: object.clone(),
            key: format!(
                "{}|{}|{}|{}",
                self.conn.server_guid(),
                object.0,
                window.1,
                object.1,
            ),
            window,
        })
    }

    fn window(&self, object: &Object) -> Option<Object> {
        let mut current = object.clone();
        let mut filler = false;
        for _ in 0..MAX_PARENTS {
            let (name, path) = self.property(&current, ACCESSIBLE, "Parent")?;
            let parent = Object(name, path);
            if parent.0 != object.0 {
                return None;
            }
            // Qt (в том числе Telegram Desktop) даёт роль Filler и главному
            // QWidget, и вложенным контейнерам. Окном считаем только прямого
            // потомка корня приложения. Активность проверяется в field().
            if parent.1.as_str() == ROOT {
                return filler.then_some(current);
            }
            filler = match self.role(&parent)? {
                ROLE_PASSWORD_TEXT => return None,
                ROLE_DIALOG | ROLE_FRAME | ROLE_WINDOW => return Some(parent),
                role => role == ROLE_FILLER,
            };
            current = parent;
        }
        None
    }

    fn children(&self, object: &Object) -> Option<Vec<Object>> {
        let children: Vec<Object> = self.read(object, ACCESSIBLE, "GetChildren", &())?;
        (children.len() <= MAX_NODES).then_some(children)
    }

    /// Только начальное обнаружение, если событие уже было до подключения.
    /// Содержимое окон не запрашиваем, обходим лишь дерево активного окна.
    fn scan(&self) -> Option<Object> {
        let apps: Vec<Object> = self.call(REGISTRY, ROOT, ACCESSIBLE, "GetChildren", &())?;
        if apps.len() > MAX_NODES {
            return None;
        }
        let mut window = None;
        let mut budget = MAX_NODES.checked_sub(apps.len())?;
        for app in apps {
            let children = self.children(&app)?;
            budget = budget.checked_sub(children.len())?;
            for child in children {
                if self.active(&child)? && window.replace(child).is_some() {
                    return None;
                }
            }
        }

        let window = window?;
        let qt_container = self.role(&window)? == ROLE_FILLER;
        let mut pending = self.children(&window)?;
        budget = budget.checked_sub(pending.len())?;
        let mut lists = Vec::new();
        let mut focused = None;
        loop {
            let Some(node) = pending.pop() else {
                // В Telegram сотни строк списка исчерпывают лимит до поля
                // сообщения. Раскрываем списки в последнюю очередь и только
                // если снаружи нет фокуса. Лимиты и проверка поля те же.
                if focused.is_some() || lists.is_empty() {
                    return focused;
                }
                pending = self.children(&lists.pop()?)?;
                budget = budget.checked_sub(pending.len())?;
                continue;
            };
            let state = self.state(&node)?;
            if state & (DEFUNCT | STALE) != 0 {
                return None;
            }
            if state & FOCUSED != 0 && focused.replace(node.clone()).is_some() {
                return None;
            }
            if state & SHOWING != 0 && state & FOCUSED == 0 {
                if qt_container && state & EDITABLE == 0 && self.role(&node)? == ROLE_LIST {
                    lists.push(node);
                    continue;
                }
                let children = self.children(&node)?;
                budget = budget.checked_sub(children.len())?;
                pending.extend(children);
            }
        }
    }

    fn caret(&self, object: &Object) -> Option<i32> {
        let offset = self.property(object, TEXT, "CaretOffset")?;
        let selections: i32 = self.read(object, TEXT, "GetNSelections", &())?;
        (offset >= 0 && selections == 0).then_some(offset)
    }

    fn matches(&self, field: &Field, expected: &Expected) -> Option<bool> {
        let caret = self.caret(&field.object)?;
        let start = caret
            .checked_sub(expected.length)
            .filter(|&start| start >= 0)?;
        let matched = if expected.require_boundary {
            let count: i32 = self.property(&field.object, TEXT, "CharacterCount")?;
            if !(caret..=MAX_FIELD_CHARS).contains(&count) {
                return None;
            }
            let text: String = self.read(&field.object, TEXT, "GetText", &(0, count))?;
            text.chars().count() == count as usize
                && unique_occurrence(&text, &expected.text, start as usize)
                && self.property::<i32>(&field.object, TEXT, "CharacterCount")? == count
        } else {
            let text: String = self.read(&field.object, TEXT, "GetText", &(start, caret))?;
            text == expected.text
        };
        Some(
            matched
                && self.caret(&field.object)? == caret
                && self.editable(&field.object)?
                && self.active(&field.window)?,
        )
    }
}

fn text_length(expected: &str, require_boundary: bool) -> Option<i32> {
    if expected.is_empty() || expected.len() > MAX_WORD * 4 {
        return None;
    }
    if require_boundary {
        let word = expected.trim_end_matches(' ');
        if word.is_empty() || word.chars().any(|c| c.is_whitespace() || c.is_control()) {
            return None;
        }
    }
    let length = expected.chars().count();
    (length <= MAX_WORD).then_some(length as i32)
}

/// Ищем во всём поле, а не только перед курсором: иначе после возврата
/// одинаковое слово в другой строке выглядело бы тем же самым.
pub(crate) fn unique_occurrence(text: &str, expected: &str, wanted_start: usize) -> bool {
    let (mut boundary, mut found) = (true, false);
    let bare_word = expected.trim_end_matches(' ');
    for (offset, (byte, ch)) in text.char_indices().enumerate() {
        if let Some(suffix) = text[byte..].strip_prefix(bare_word) {
            // Даже совпадение внутри другого фрагмента — повод отказаться:
            // курсор мог стоять после набранного слова посреди строки.
            if found
                || offset != wanted_start
                || !boundary
                || suffix
                    .chars()
                    .next()
                    .is_some_and(|c| c.is_alphanumeric() || c == '_')
                || !text[byte..].starts_with(expected)
            {
                return false;
            }
            found = true;
        }
        boundary = ch.is_whitespace();
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    // Как в Telegram Desktop: и окно, и промежуточный контейнер имеют
    // роль Filler. Большой список встречается раньше поля при обходе.
    struct Node {
        owner: String,
        parent: &'static str,
        role: u32,
        state: u64,
        children: Vec<&'static str>,
    }

    #[zbus::interface(name = "org.a11y.atspi.Accessible")]
    impl Node {
        #[zbus(property)]
        fn parent(&self) -> (String, OwnedObjectPath) {
            (self.owner.clone(), self.parent.try_into().unwrap())
        }

        fn get_role(&self) -> u32 {
            self.role
        }

        fn get_state(&self) -> Vec<u32> {
            vec![self.state as u32, (self.state >> 32) as u32]
        }

        fn get_children(&self) -> Vec<(String, OwnedObjectPath)> {
            self.children
                .iter()
                .map(|&path| (self.owner.clone(), path.try_into().unwrap()))
                .collect()
        }
    }

    #[test]
    fn qt_window_with_nested_fillers_and_long_list() {
        use crate::testutil::{TestBus, skip};
        let Some(bus) = TestBus::start() else {
            return skip("нет dbus-daemon");
        };
        let connect = || {
            Builder::address(bus.address.as_str())
                .unwrap()
                .build()
                .unwrap()
        };
        let server = connect();
        server.request_name(REGISTRY).unwrap();
        let owner = server.unique_name().unwrap();
        let edit = FOCUSED | EDITABLE | ENABLED | SENSITIVE | SHOWING;
        let active = ACTIVE | SHOWING;
        let text = 61;
        for (path, parent, role, state, children) in [
            (ROOT, ROOT, 75, SHOWING, vec!["/app"]),
            ("/app", ROOT, 75, SHOWING, vec!["/window"]),
            (
                "/window",
                ROOT,
                ROLE_FILLER,
                active,
                vec!["/panel", "/list"],
            ),
            (
                "/list",
                "/window",
                ROLE_LIST,
                SHOWING,
                vec!["/item"; MAX_NODES + 1],
            ),
            ("/panel", "/window", ROLE_FILLER, SHOWING, vec!["/input"]),
            ("/input", "/panel", text, edit, vec![]),
            ("/inactive", ROOT, ROLE_FILLER, SHOWING, vec![]),
            ("/nested", "/inactive", ROLE_FILLER, active, vec![]),
            ("/hidden", "/nested", text, edit, vec![]),
            ("/password", "/panel", ROLE_PASSWORD_TEXT, edit, vec![]),
            ("/readonly", "/panel", text, edit | READ_ONLY, vec![]),
            ("/other", ROOT, ROLE_UNKNOWN, active, vec![]),
            ("/unknown", "/other", text, edit, vec![]),
            ("/frame", ROOT, ROLE_FRAME, active, vec![]),
            ("/standard", "/frame", text, edit, vec![]),
        ] {
            server
                .object_server()
                .at(
                    path,
                    Node {
                        owner: owner.to_string(),
                        parent,
                        role,
                        state,
                        children,
                    },
                )
                .unwrap();
        }
        let conn = connect();
        let probe = Probe {
            conn: &conn,
            deadline: Instant::now() + Duration::from_secs(2),
        };
        let object = |path: &str| Object(owner.clone(), path.try_into().unwrap());
        let input = probe.scan().unwrap();
        assert_eq!(input, object("/input"));
        assert_eq!(probe.field(&input).unwrap().window, object("/window"));
        assert_eq!(
            probe.field(&object("/standard")).unwrap().window,
            object("/frame")
        );
        for path in ["/hidden", "/password", "/readonly", "/unknown"] {
            assert!(probe.field(&object(path)).is_none(), "{path}");
        }
    }

    #[test]
    fn only_a_recent_observed_focus_event_can_delay_a_probe() {
        let now = Instant::now();
        let settle = now + FOCUS_SETTLE;
        let deadline = now + QUERY_TIME;
        assert_eq!(
            focus_retry_delay(now, Some(settle), deadline),
            Some(FOCUS_SETTLE)
        );
        assert_eq!(focus_retry_delay(now, None, deadline), None);
        assert_eq!(focus_retry_delay(settle, Some(settle), deadline), None);
        assert_eq!(focus_retry_delay(now, Some(deadline), deadline), None);
    }

    #[test]
    fn word_offsets_are_character_offsets_and_include_spaces() {
        assert_eq!(text_length("Привет  ", true), Some(8));
        assert_eq!(text_length("dhji!", true), Some(5));
        assert_eq!(text_length("", true), None);
        assert_eq!(text_length("   ", true), None);
        assert_eq!(text_length("two words", true), None);
        assert_eq!(text_length("word\n", true), None);
        assert_eq!(text_length(&"ж".repeat(MAX_WORD + 1), true), None);
        assert_eq!(text_length("два слова\n", false), Some(10));
    }

    #[test]
    fn recovery_needs_exact_character_offset_and_one_whole_word() {
        assert!(unique_occurrence("Привет  ", "Привет  ", 0));
        assert!(unique_occurrence("é Привет  last", "Привет  ", 2));
        assert!(unique_occurrence("other\nПривет", "Привет", 6));
        assert!(!unique_occurrence("Привет other Привет", "Привет", 0));
        assert!(!unique_occurrence("Привет other Привет", "Привет", 13));
        assert!(!unique_occurrence("Привет other Привет  ", "Привет  ", 13));
        assert!(!unique_occurrence("яПривет  ", "Привет  ", 1));
        assert!(!unique_occurrence("Приветx", "Привет", 0));
        assert!(unique_occurrence("Привет,", "Привет", 0));
        assert!(!unique_occurrence("Привет, Привет", "Привет", 8));
        assert!(!unique_occurrence("aПриветx Привет", "Привет", 9));
        assert!(!unique_occurrence(" Привет ", "Привет  ", 1));
        assert!(!unique_occurrence(" Привет", "Привет", 0));
    }
}
