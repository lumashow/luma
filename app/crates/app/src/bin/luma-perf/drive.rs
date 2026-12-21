//! Press what a person would press, in the real window.
//!
//! The window is the real one on its own event loop, so a step sends its
//! input through Rune's inspect socket and waits for the app to draw, as a
//! person does.

use std::io::{BufRead as _, BufReader, Write as _};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use luma_core::Luma;
use rune::AppHandle;
use serde_json::{Value, json};

/// How long a step waits for what it needs. Long, because the first frames
/// compile every render pipeline.
pub const PATIENCE: Duration = Duration::from_secs(180);

pub struct Driver {
    nodes: Arc<Mutex<Vec<Node>>>,
    socket: Mutex<(BufReader<UnixStream>, UnixStream, u64)>,
    app: AppHandle<Luma>,
}

impl Driver {
    /// Connect once the window has opened the socket.
    pub fn connect(
        nodes: Arc<Mutex<Vec<Node>>>,
        socket: &Path,
        app: AppHandle<Luma>,
    ) -> Result<Self, String> {
        let started = Instant::now();
        let stream = loop {
            match UnixStream::connect(socket) {
                Ok(stream) => break stream,
                Err(error) if started.elapsed() > PATIENCE => {
                    return Err(format!(
                        "the window never opened its inspect socket {}: {error}",
                        socket.display()
                    ));
                }
                Err(_) => std::thread::sleep(Duration::from_millis(50)),
            }
        };
        let reader = BufReader::new(
            stream
                .try_clone()
                .map_err(|error| format!("inspect socket: {error}"))?,
        );
        Ok(Self {
            nodes,
            socket: Mutex::new((reader, stream, 0)),
            app,
        })
    }

    /// The controls of the last drawn frame.
    pub fn nodes(&self) -> Vec<Node> {
        self.nodes.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub fn wait(&self, time: Duration) {
        std::thread::sleep(time);
    }

    /// Wait until `find` answers from a drawn frame.
    pub fn until<T>(
        &self,
        what: &str,
        mut find: impl FnMut(&[Node]) -> Option<T>,
    ) -> Result<T, String> {
        let started = Instant::now();
        loop {
            let nodes = self.nodes();
            if let Some(found) = find(&nodes) {
                return Ok(found);
            }
            if started.elapsed() > PATIENCE {
                // Controls, not the words around them: a chat's text would
                // fill the list.
                let seen: Vec<String> = nodes
                    .iter()
                    .filter(|node| node.role != "text" && node.role != "chip")
                    .take(80)
                    .map(|node| format!("{}:{}", node.role, node.label))
                    .collect();
                return Err(format!(
                    "never saw {what} in {} s; the last frame had {} nodes: {}",
                    PATIENCE.as_secs(),
                    nodes.len(),
                    seen.join(", ")
                ));
            }
            self.wait(Duration::from_millis(30));
        }
    }

    /// Wait for the `role` control labelled `label` to be on screen and
    /// enabled, then click its middle.
    pub fn press(&self, role: &str, label: &str) -> Result<(), String> {
        let node = self.until(&format!("the {role} {label:?}"), |nodes| {
            find(nodes, role, label)
                .filter(|node| node.enabled && node.bounds[2] > 0.0 && node.bounds[3] > 0.0)
                .cloned()
        })?;
        self.click(center(node.bounds))
    }

    pub fn click(&self, (x, y): (f32, f32)) -> Result<(), String> {
        self.call("input", json!({ "type": "click", "x": x, "y": y }))
            .map(|_| ())
    }

    /// Type `text` into the focused control.
    pub fn type_text(&self, text: &str) -> Result<(), String> {
        self.call("input", json!({ "type": "type", "text": text }))
            .map(|_| ())
    }

    /// Press the key named `name` in the focused control.
    pub fn key(&self, name: &str) -> Result<(), String> {
        self.call("input", json!({ "type": "key", "name": name }))
            .map(|_| ())
    }

    /// Write a PNG of the frame the window presented to `path`.
    pub fn snap(&self, path: &Path) -> Result<(), String> {
        let path =
            std::path::absolute(path).map_err(|error| format!("{}: {error}", path.display()))?;
        self.call("snap", json!({ "path": path })).map(|_| ())
    }

    /// Run the action named `name`, as its key binding would.
    pub fn action(&self, name: &str) -> Result<(), String> {
        let action =
            luma_core::Action::parse(name).ok_or_else(|| format!("{name}: no such action"))?;
        self.app.update(move |luma, tx| {
            luma.act(action, tx);
        });
        Ok(())
    }

    fn call(&self, method: &str, params: Value) -> Result<Value, String> {
        let mut socket = self.socket.lock().unwrap_or_else(|e| e.into_inner());
        let (reader, writer, id) = &mut *socket;
        *id += 1;
        let request = json!({ "jsonrpc": "2.0", "id": *id, "method": method, "params": params });
        writeln!(writer, "{request}").map_err(|error| format!("inspect socket: {error}"))?;
        let mut line = String::new();
        reader
            .read_line(&mut line)
            .map_err(|error| format!("inspect socket: {error}"))?;
        let reply: Value =
            serde_json::from_str(&line).map_err(|error| format!("inspect socket: {error}"))?;
        match reply.get("error") {
            Some(error) => Err(format!("{method}: {error}")),
            None => Ok(reply["result"].clone()),
        }
    }
}

/// A control in a drawn frame: an element `luma_ui::node` gave a test id,
/// `"<role>[ focused][ disabled]"`.
#[derive(Clone)]
pub struct Node {
    pub role: String,
    pub label: String,
    /// `[x, y, width, height]`.
    pub bounds: [f32; 4],
    pub enabled: bool,
}

/// The controls `rt` drew last, leaving out the ones playing their exit.
pub fn read_nodes<S: 'static>(rt: &rune::Runtime<S>) -> Vec<Node> {
    rt.elements()
        .into_iter()
        .filter(|element| !element.exiting)
        .filter_map(|element| {
            let id = element.test_id?;
            let mut words = id.split_whitespace();
            let role = words.next()?.to_owned();
            Some(Node {
                role,
                label: element.label.or(element.text).unwrap_or_default(),
                bounds: element.rect,
                enabled: !words.any(|word| word == "disabled"),
            })
        })
        .collect()
}

pub fn find<'a>(nodes: &'a [Node], role: &str, label: &str) -> Option<&'a Node> {
    nodes
        .iter()
        .find(|node| node.role == role && node.label == label)
}

pub fn center([x, y, width, height]: [f32; 4]) -> (f32, f32) {
    (x + width / 2.0, y + height / 2.0)
}
