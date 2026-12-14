//! A bridge's REST interface (CLIP v2): pairing, its lamps, and the
//! entertainment area Luma streams to.
//!
//! Luma owns one area on each bridge, named [`AREA`], and rewrites it from
//! the venue each time it starts streaming: which lamps it holds and where
//! they are. The venue is the source; nobody sets the area up in the Hue
//! app, and an area made there is left alone.

use std::time::Duration;

use serde_json::{json, Value};

use super::Bridge;
use crate::models::hue::HueLight;

/// The name of the area Luma owns on a bridge.
pub(crate) const AREA: &str = "Luma";
const TIMEOUT: Duration = Duration::from_secs(5);

/// A bridge serves HTTPS with a certificate signed by its maker for its own
/// id, not for its address, so a stock client refuses it. The certificate is
/// not checked. What that risks is the application key, to someone already
/// on the network who answers in the bridge's place; the stream itself is
/// keyed by the client key, which only crosses the network once, at pairing.
fn http() -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .danger_accept_invalid_certs(true)
        .timeout(TIMEOUT)
        .build()
        .map_err(|e| format!("Failed to build the Hue client: {e}"))
}

fn unreachable(address: &str) -> impl Fn(reqwest::Error) -> String + '_ {
    move |error| {
        if error.is_timeout() || error.is_connect() {
            format!("The Hue bridge at {address} does not answer")
        } else {
            format!("The Hue bridge at {address} gave no usable answer: {error}")
        }
    }
}

/// The id and name of the bridge at `address`, which it tells anyone.
pub(crate) async fn identify(address: &str) -> Result<(String, String), String> {
    let config: Value = http()?
        .get(format!("https://{address}/api/0/config"))
        .send()
        .await
        .map_err(unreachable(address))?
        .json()
        .await
        .map_err(unreachable(address))?;
    let id = config["bridgeid"]
        .as_str()
        .ok_or_else(|| format!("Nothing at {address} says it is a Hue bridge"))?
        .to_ascii_lowercase();
    let name = config["name"].as_str().unwrap_or("Hue Bridge").to_owned();
    Ok((id, name))
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum PairError {
    /// Its link button was not pressed in the last half minute.
    NotPressed,
    Other(String),
}

/// Ask the bridge at `address` for keys: an application key and the client
/// key of the entertainment stream. It gives them for half a minute after
/// its link button is pressed.
pub(crate) async fn pair(address: &str) -> Result<(String, String), PairError> {
    let other = |e: String| PairError::Other(e);
    let reply: Value = http()
        .map_err(other)?
        .post(format!("https://{address}/api"))
        .json(&json!({"devicetype": "luma#app", "generateclientkey": true}))
        .send()
        .await
        .map_err(unreachable(address))
        .map_err(other)?
        .json()
        .await
        .map_err(unreachable(address))
        .map_err(other)?;
    paired(&reply)
}

fn paired(reply: &Value) -> Result<(String, String), PairError> {
    let first = &reply[0];
    if let (Some(username), Some(client_key)) = (
        first["success"]["username"].as_str(),
        first["success"]["clientkey"].as_str(),
    ) {
        return Ok((username.to_owned(), client_key.to_owned()));
    }
    // 101 is "link button not pressed".
    if first["error"]["type"].as_u64() == Some(101) {
        return Err(PairError::NotPressed);
    }
    Err(PairError::Other(format!(
        "The Hue bridge refused to pair: {}",
        first["error"]["description"]
            .as_str()
            .unwrap_or("it did not say why")
    )))
}

/// One channel of an area: the number the stream addresses it by, and the
/// cell of the lamp it lights.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Channel {
    pub id: u8,
    pub light: String,
    pub cell: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Area {
    pub id: String,
    pub channels: Vec<Channel>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Streamer {
    /// This application's.
    Ours,
    /// Another application has taken the lamps.
    Another,
    /// Nobody's: the bridge closed the stream, as it does when it hears
    /// nothing for ten seconds.
    Nobody,
}

pub(crate) struct Clip {
    http: reqwest::Client,
    address: String,
    username: String,
}

impl Clip {
    pub fn new(bridge: &Bridge) -> Result<Self, String> {
        Ok(Self {
            http: http()?,
            address: bridge.address.clone(),
            username: bridge.username.clone(),
        })
    }

    async fn call(
        &self,
        method: reqwest::Method,
        resource: &str,
        body: Option<Value>,
    ) -> Result<Value, String> {
        let mut request = self
            .http
            .request(
                method,
                format!("https://{}/clip/v2/resource/{resource}", self.address),
            )
            .header("hue-application-key", &self.username);
        if let Some(body) = body {
            request = request.json(&body);
        }
        let response = request.send().await.map_err(unreachable(&self.address))?;
        if response.status() == reqwest::StatusCode::FORBIDDEN {
            return Err("The Hue bridge no longer knows this machine. Pair with it again.".into());
        }
        let reply: Value = response.json().await.map_err(unreachable(&self.address))?;
        match reply["errors"].as_array().and_then(|errors| errors.first()) {
            Some(error) => Err(format!(
                "The Hue bridge refused: {}",
                error["description"]
                    .as_str()
                    .unwrap_or("it did not say why")
            )),
            None => Ok(reply),
        }
    }

    /// What the bridge calls this application: the identity of its stream.
    pub async fn application_id(&self) -> Result<String, String> {
        let response = self
            .http
            .get(format!("https://{}/auth/v1", self.address))
            .header("hue-application-key", &self.username)
            .send()
            .await
            .map_err(unreachable(&self.address))?;
        response
            .headers()
            .get("hue-application-id")
            .and_then(|id| id.to_str().ok())
            .map(str::to_owned)
            .ok_or_else(|| {
                "The Hue bridge no longer knows this machine. Pair with it again.".to_owned()
            })
    }

    pub async fn lights(&self) -> Result<Vec<HueLight>, String> {
        let services = self
            .call(reqwest::Method::GET, "entertainment", None)
            .await?;
        let named = self.call(reqwest::Method::GET, "light", None).await?;
        Ok(lights(&services, &named))
    }

    /// Make Luma's area hold `lights`, each a lamp and where it is, in the
    /// bridge's terms (−1 to 1 across, into and up the room).
    pub async fn write_area(&self, lights: &[(String, [f64; 3])]) -> Result<Area, String> {
        let locations = json!({"service_locations": lights.iter().map(|(light, [x, y, z])| json!({
            "service": {"rid": light, "rtype": "entertainment"},
            "positions": [{"x": x, "y": y, "z": z}],
        })).collect::<Vec<_>>()});
        let areas = self
            .call(reqwest::Method::GET, "entertainment_configuration", None)
            .await?;
        let ours = areas["data"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|area| area["metadata"]["name"] == AREA)
            .and_then(|area| area["id"].as_str());
        let id = match ours {
            Some(id) => {
                let path = format!("entertainment_configuration/{id}");
                // An area cannot change while it streams; one left
                // streaming by a run that never stopped it is stopped.
                self.call(reqwest::Method::PUT, &path, Some(json!({"action": "stop"})))
                    .await?;
                self.call(
                    reqwest::Method::PUT,
                    &path,
                    Some(json!({"locations": locations})),
                )
                .await?;
                id.to_owned()
            }
            None => {
                let made = self
                    .call(
                        reqwest::Method::POST,
                        "entertainment_configuration",
                        Some(json!({
                            "metadata": {"name": AREA},
                            "configuration_type": "music",
                            "locations": locations,
                        })),
                    )
                    .await?;
                made["data"][0]["rid"]
                    .as_str()
                    .ok_or("The Hue bridge made an area and did not say which")?
                    .to_owned()
            }
        };
        let read = self
            .call(
                reqwest::Method::GET,
                &format!("entertainment_configuration/{id}"),
                None,
            )
            .await?;
        Ok(Area {
            channels: channels(&read["data"][0]),
            id,
        })
    }

    /// Where the bridge's other areas, the ones made in the Hue app, put
    /// each lamp: −1 to 1 across, into and up the room. A lamp in none of
    /// them has no place.
    pub async fn places(&self) -> Result<Vec<(String, [f64; 3])>, String> {
        let areas = self
            .call(reqwest::Method::GET, "entertainment_configuration", None)
            .await?;
        Ok(places(&areas))
    }

    /// Hand `area`'s lamps to the stream, or with `on` false give them
    /// back: they return to what they were.
    pub async fn stream(&self, area: &str, on: bool) -> Result<(), String> {
        self.call(
            reqwest::Method::PUT,
            &format!("entertainment_configuration/{area}"),
            Some(json!({"action": if on { "start" } else { "stop" }})),
        )
        .await
        .map(|_| ())
    }

    /// Whose `area`'s stream is now, `application_id` being this
    /// application's.
    pub async fn streamer(&self, area: &str, application_id: &str) -> Result<Streamer, String> {
        let read = self
            .call(
                reqwest::Method::GET,
                &format!("entertainment_configuration/{area}"),
                None,
            )
            .await?;
        Ok(streamer(&read["data"][0], application_id))
    }
}

fn lights(services: &Value, named: &Value) -> Vec<HueLight> {
    let name = |light: &str| {
        named["data"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|l| l["id"] == light)
            .and_then(|l| l["metadata"]["name"].as_str())
    };
    let mut lights: Vec<HueLight> = services["data"]
        .as_array()
        .into_iter()
        .flatten()
        // A bridge lists itself too: it passes the stream on and shows none
        // of it.
        .filter(|service| service["renderer"] == true)
        .filter_map(|service| {
            let id = service["id"].as_str()?;
            let light = service["renderer_reference"]["rid"].as_str();
            Some(HueLight {
                id: id.to_owned(),
                name: light.and_then(name).unwrap_or("Hue light").to_owned(),
                cells: service["segments"]["segments"]
                    .as_array()
                    .map_or(1, Vec::len)
                    .max(1),
            })
        })
        .collect();
    lights.sort_by(|a, b| a.name.cmp(&b.name).then(a.id.cmp(&b.id)));
    lights
}

fn places(areas: &Value) -> Vec<(String, [f64; 3])> {
    let mut places: Vec<(String, [f64; 3])> = Vec::new();
    let theirs = areas["data"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|area| area["metadata"]["name"] != AREA);
    for location in theirs.flat_map(|area| {
        area["locations"]["service_locations"]
            .as_array()
            .into_iter()
            .flatten()
    }) {
        let (Some(light), Some(at)) = (
            location["service"]["rid"].as_str(),
            location["positions"].get(0),
        ) else {
            continue;
        };
        if places.iter().all(|(placed, _)| placed != light) {
            let axis = |name: &str| at[name].as_f64().unwrap_or(0.).clamp(-1., 1.);
            places.push((light.to_owned(), [axis("x"), axis("y"), axis("z")]));
        }
    }
    places
}

fn channels(area: &Value) -> Vec<Channel> {
    area["channels"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|channel| {
            let member = &channel["members"][0];
            Some(Channel {
                id: u8::try_from(channel["channel_id"].as_u64()?).ok()?,
                light: member["service"]["rid"].as_str()?.to_owned(),
                cell: member["index"].as_u64().unwrap_or(0) as usize,
            })
        })
        .collect()
}

fn streamer(area: &Value, application_id: &str) -> Streamer {
    if area["status"] != "active" {
        return Streamer::Nobody;
    }
    match area["active_streamer"]["rid"].as_str() {
        Some(rid) if rid != application_id => Streamer::Another,
        _ => Streamer::Ours,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The answers below are a bridge's own (a BSB002, software 1.78), cut
    /// down to what is read.
    #[test]
    fn a_bridge_gives_keys_only_after_its_button_is_pressed() {
        let refused = json!([{"error": {"type": 101, "address": "", "description": "link button not pressed"}}]);
        assert_eq!(paired(&refused), Err(PairError::NotPressed));
        let given = json!([{"success": {"username": "user", "clientkey": "00FF"}}]);
        assert_eq!(paired(&given), Ok(("user".into(), "00FF".into())));
        assert!(matches!(paired(&json!([])), Err(PairError::Other(_))));
    }

    #[test]
    fn lamps_are_the_services_that_show_light_named_for_their_light() {
        let services = json!({"data": [
            {"id": "bridge", "renderer": false, "proxy": true},
            {"id": "ent-2", "renderer": true, "renderer_reference": {"rid": "light-2", "rtype": "light"},
             "segments": {"segments": [{"start": 0, "length": 1}]}},
            {"id": "ent-1", "renderer": true, "renderer_reference": {"rid": "light-1", "rtype": "light"},
             "segments": {"segments": [{"start": 0, "length": 2}, {"start": 2, "length": 2}, {"start": 4, "length": 3}]}},
        ]});
        let named = json!({"data": [
            {"id": "light-1", "metadata": {"name": "Desk strip"}},
            {"id": "light-2", "metadata": {"name": "Sofa"}},
        ]});
        assert_eq!(
            lights(&services, &named),
            [
                HueLight {
                    id: "ent-1".into(),
                    name: "Desk strip".into(),
                    cells: 3
                },
                HueLight {
                    id: "ent-2".into(),
                    name: "Sofa".into(),
                    cells: 1
                },
            ]
        );
    }

    /// A lamp's place is the one the Hue app gave it: the first area that
    /// has it, and never Luma's own, which was written from a venue.
    #[test]
    fn a_lamp_is_where_the_hue_app_put_it() {
        let location = |light: &str, x: f64| {
            json!({"service": {"rid": light, "rtype": "entertainment"},
                   "positions": [{"x": x, "y": 0.5, "z": 0.0}]})
        };
        let areas = json!({"data": [
            {"metadata": {"name": AREA}, "locations": {"service_locations": [location("ent-1", -0.9)]}},
            {"metadata": {"name": "TV"}, "locations": {"service_locations": [location("ent-1", 0.25), location("ent-2", 7.0)]}},
            {"metadata": {"name": "Music"}, "locations": {"service_locations": [location("ent-1", 0.75)]}},
        ]});
        assert_eq!(
            places(&areas),
            [
                ("ent-1".to_owned(), [0.25, 0.5, 0.0]),
                ("ent-2".to_owned(), [1.0, 0.5, 0.0])
            ]
        );
    }

    #[test]
    fn an_area_says_which_lamp_each_channel_lights_and_whose_its_stream_is() {
        let area = json!({
            "status": "active",
            "active_streamer": {"rid": "app-1", "rtype": "auth_v1"},
            "channels": [
                {"channel_id": 0, "position": {"x": 0.9, "y": 0.5, "z": 0.0},
                 "members": [{"service": {"rtype": "entertainment", "rid": "ent-2"}, "index": 0}]},
                {"channel_id": 1, "position": {"x": 0.0, "y": 0.0, "z": 0.0},
                 "members": [{"service": {"rtype": "entertainment", "rid": "ent-1"}, "index": 2}]},
            ],
        });
        assert_eq!(
            channels(&area),
            [
                Channel {
                    id: 0,
                    light: "ent-2".into(),
                    cell: 0
                },
                Channel {
                    id: 1,
                    light: "ent-1".into(),
                    cell: 2
                },
            ]
        );
        assert_eq!(streamer(&area, "app-1"), Streamer::Ours);
        assert_eq!(streamer(&area, "app-2"), Streamer::Another);
        assert_eq!(
            streamer(&json!({"status": "inactive"}), "app-1"),
            Streamer::Nobody
        );
    }
}
