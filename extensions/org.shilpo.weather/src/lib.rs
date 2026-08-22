#![cfg_attr(not(any(target_arch = "wasm32", test)), allow(dead_code))]

use serde::Deserialize;
use serde_json::{Value, json};

const GEOCODE_REQUEST: &str = "weather-geocode";
const IP_GEOCODE_REQUEST: &str = "weather-ip-geocode";
const FORECAST_REQUEST: &str = "weather-forecast";
const AIR_QUALITY_REQUEST: &str = "weather-air-quality";

const HOURLY_HOURS: usize = 8;
const DAILY_DAYS: usize = 6;

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
enum LocationMode {
    #[default]
    Automatic,
    Manual,
    Ip,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(default)]
struct WeatherSettings {
    location_mode: LocationMode,
    location: String,
    latitude: Option<f64>,
    longitude: Option<f64>,
    temperature_unit: TemperatureUnit,
    refresh_minutes: u32,
    show_condition: bool,
}

impl Default for WeatherSettings {
    fn default() -> Self {
        Self {
            location_mode: LocationMode::Automatic,
            location: String::new(),
            latitude: None,
            longitude: None,
            temperature_unit: TemperatureUnit::Celsius,
            refresh_minutes: 30,
            show_condition: false,
        }
    }
}

impl WeatherSettings {
    fn normalized(mut self) -> Self {
        self.location = self.location.trim().to_owned();
        self.refresh_minutes = self.refresh_minutes.clamp(15, 180);
        if !matches!(self.latitude, Some(value) if (-90.0..=90.0).contains(&value))
            || !matches!(self.longitude, Some(value) if (-180.0..=180.0).contains(&value))
        {
            self.latitude = None;
            self.longitude = None;
        }
        self
    }

    fn has_coordinates(&self) -> bool {
        self.latitude.is_some() && self.longitude.is_some()
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
enum TemperatureUnit {
    #[default]
    Celsius,
    Fahrenheit,
}

impl TemperatureUnit {
    fn query_value(self) -> &'static str {
        match self {
            Self::Celsius => "celsius",
            Self::Fahrenheit => "fahrenheit",
        }
    }

    fn fallback_symbol(self) -> &'static str {
        match self {
            Self::Celsius => "°C",
            Self::Fahrenheit => "°F",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
struct Location {
    latitude: f64,
    longitude: f64,
}

#[derive(Clone, Debug, PartialEq)]
struct WeatherSnapshot {
    temperature: f64,
    unit: String,
    weather_code: i32,
    is_day: bool,
    apparent_temperature: Option<f64>,
    humidity: Option<f64>,
    wind_speed: Option<f64>,
    precipitation_probability: Option<f64>,
}

#[derive(Clone, Debug, PartialEq)]
struct HourlyEntry {
    label: String,
    temperature: f64,
    weather_code: i32,
    precipitation_probability: Option<f64>,
}

#[derive(Clone, Debug, PartialEq)]
struct DailyEntry {
    label: String,
    is_today: bool,
    high: f64,
    low: f64,
    weather_code: i32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct AirQualityInfo {
    us_aqi: i32,
}

impl AirQualityInfo {
    fn category(self) -> &'static str {
        match self.us_aqi {
            0..=50 => "Good",
            51..=100 => "Moderate",
            101..=150 => "Unhealthy for sensitive groups",
            151..=200 => "Unhealthy",
            201..=300 => "Very unhealthy",
            _ => "Hazardous",
        }
    }

    fn is_unhealthy(self) -> bool {
        self.us_aqi > 100
    }
}

#[derive(Default)]
struct WeatherState {
    settings: WeatherSettings,
    location: Option<Location>,
    snapshot: Option<WeatherSnapshot>,
    hourly: Vec<HourlyEntry>,
    daily: Vec<DailyEntry>,
    air_quality: Option<AirQualityInfo>,
    air_quality_error: Option<String>,
    loading: bool,
    error: Option<String>,
    minutes_since_refresh: u32,
    request_serial: u64,
    active_request: Option<(String, RequestKind)>,
    active_air_quality_request: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum RequestKind {
    Geocode,
    IpGeocode,
    Forecast,
}

impl WeatherState {
    fn handle_event(&mut self, event: Event) -> Vec<Value> {
        match event {
            Event::ContributionSettingsChanged {
                contribution_id,
                settings,
                ..
            } if contribution_id == "bar" => {
                let next = serde_json::from_value::<WeatherSettings>(settings)
                    .unwrap_or_default()
                    .normalized();
                if next != self.settings {
                    self.settings = next;
                    self.location = None;
                    self.snapshot = None;
                    self.loading = false;
                    self.error = None;
                    self.minutes_since_refresh = 0;
                    self.active_request = None;
                }
                self.start_refresh()
            }
            Event::TimerFired { name } if name == "minute" => {
                self.minutes_since_refresh = self.minutes_since_refresh.saturating_add(1);
                if self.minutes_since_refresh >= self.settings.refresh_minutes && !self.loading {
                    self.start_refresh()
                } else {
                    Vec::new()
                }
            }
            Event::NetworkChanged { connected } if connected && !self.loading => {
                if self.snapshot.is_none() || self.error.is_some() {
                    self.start_refresh()
                } else {
                    Vec::new()
                }
            }
            Event::LocationResponse {
                latitude,
                longitude,
                ..
            } => {
                self.loading = false;
                if let (Some(lat), Some(lon)) = (latitude, longitude) {
                    self.location = Some(Location {
                        latitude: lat,
                        longitude: lon,
                    });
                    self.request_forecast()
                } else {
                    self.refresh_manual_or_fallback()
                }
            }
            Event::HttpResponse {
                request_id,
                status,
                body,
                error,
            } => self.handle_http_response(&request_id, status, &body, error),
            Event::Input {
                contribution_id,
                event_id,
                ..
            } if (contribution_id == "bar" || contribution_id == "weather-menu")
                && event_id == "refresh" =>
            {
                self.start_refresh()
            }
            // Opening the card is a natural moment to check for stale data -- the periodic
            // minute timer already does the same staleness check, this just gives the user an
            // immediate, opportunistic refresh instead of making them wait for the next tick
            // or reach for the refresh button themselves.
            Event::BarMenuOpened { contribution_id } if contribution_id == "weather-menu" => {
                if !self.loading
                    && (self.snapshot.is_none()
                        || self.minutes_since_refresh >= self.settings.refresh_minutes)
                {
                    self.start_refresh()
                } else {
                    Vec::new()
                }
            }
            _ => Vec::new(),
        }
    }

    fn start_refresh(&mut self) -> Vec<Value> {
        if self.loading {
            return Vec::new();
        }
        self.error = None;
        match self.settings.location_mode {
            LocationMode::Automatic => {
                self.loading = true;
                vec![json!({ "kind": "location_read" })]
            }
            LocationMode::Ip => {
                let url = "https://ipwho.is/".to_string();
                vec![self.http_request(RequestKind::IpGeocode, IP_GEOCODE_REQUEST, url)]
            }
            LocationMode::Manual => self.refresh_manual_or_fallback(),
        }
    }

    fn refresh_manual_or_fallback(&mut self) -> Vec<Value> {
        if self.settings.has_coordinates() {
            self.location = Some(Location {
                latitude: self.settings.latitude.unwrap_or_default(),
                longitude: self.settings.longitude.unwrap_or_default(),
            });
            self.request_forecast()
        } else if self.settings.location.len() >= 2 {
            let url = format!(
                "https://geocoding-api.open-meteo.com/v1/search?name={}&count=1&language=en&format=json",
                encode_query(&self.settings.location)
            );
            vec![self.http_request(RequestKind::Geocode, GEOCODE_REQUEST, url)]
        } else {
            if self.snapshot.is_none() {
                self.error = Some("Set a weather location".into());
            }
            self.loading = false;
            vec![invalidate_bar()]
        }
    }

    fn request_forecast(&mut self) -> Vec<Value> {
        let Some(location) = &self.location else {
            return Vec::new();
        };
        let forecast_url = format!(
            "https://api.open-meteo.com/v1/forecast?latitude={:.4}&longitude={:.4}\
             &current=temperature_2m,weather_code,is_day,apparent_temperature,relative_humidity_2m,wind_speed_10m\
             &hourly=temperature_2m,weather_code,precipitation_probability\
             &daily=temperature_2m_max,temperature_2m_min,weather_code\
             &forecast_days={}&timezone=auto&temperature_unit={}",
            location.latitude,
            location.longitude,
            DAILY_DAYS,
            self.settings.temperature_unit.query_value()
        );
        let aqi_url = format!(
            "https://air-quality-api.open-meteo.com/v1/air-quality?latitude={:.4}&longitude={:.4}&current=us_aqi",
            location.latitude, location.longitude
        );
        vec![
            self.http_request(RequestKind::Forecast, FORECAST_REQUEST, forecast_url),
            self.air_quality_request(aqi_url),
        ]
    }

    fn handle_http_response(
        &mut self,
        request_id: &str,
        status: Option<u16>,
        body: &str,
        transport_error: Option<String>,
    ) -> Vec<Value> {
        if self.active_air_quality_request.as_deref() == Some(request_id) {
            return self.handle_air_quality_response(status, body, transport_error);
        }
        let Some((active_id, request_kind)) = self.active_request.as_ref() else {
            return Vec::new();
        };
        if active_id != request_id {
            return Vec::new();
        }
        let request_kind = *request_kind;
        self.active_request = None;
        self.loading = false;
        if let Some(error) = transport_error {
            return self.fail(error);
        }
        if !status.is_some_and(|status| (200..300).contains(&status)) {
            return self.fail(format!(
                "weather provider returned status {}",
                status.unwrap_or(0)
            ));
        }
        match request_kind {
            RequestKind::Geocode => match parse_location(body) {
                Ok(location) => {
                    self.location = Some(location);
                    self.request_forecast()
                }
                Err(error) => self.fail(error),
            },
            RequestKind::IpGeocode => match parse_ip_location(body) {
                Ok(location) => {
                    self.location = Some(location);
                    self.request_forecast()
                }
                Err(_error) => self.refresh_manual_or_fallback(),
            },
            RequestKind::Forecast => match parse_forecast(body, self.settings.temperature_unit) {
                Ok(parsed) => {
                    self.snapshot = Some(parsed.snapshot);
                    self.hourly = parsed.hourly;
                    self.daily = parsed.daily;
                    self.error = None;
                    self.minutes_since_refresh = 0;
                    vec![invalidate_bar()]
                }
                Err(error) => self.fail(error),
            },
        }
    }

    /// Air quality is fetched from a separate host/request than the main forecast and is
    /// tracked in its own slot (`active_air_quality_request`/`air_quality_error`) entirely
    /// independent of `self.error`/`self.loading` -- a failed or missing AQI reading must
    /// never block or blank out the rest of the card, which has everything it needs already.
    fn handle_air_quality_response(
        &mut self,
        status: Option<u16>,
        body: &str,
        transport_error: Option<String>,
    ) -> Vec<Value> {
        self.active_air_quality_request = None;
        if let Some(error) = transport_error {
            self.air_quality = None;
            self.air_quality_error = Some(error);
            return vec![invalidate_bar()];
        }
        if !status.is_some_and(|status| (200..300).contains(&status)) {
            self.air_quality = None;
            self.air_quality_error = Some(format!(
                "air quality provider returned status {}",
                status.unwrap_or(0)
            ));
            return vec![invalidate_bar()];
        }
        match parse_air_quality(body) {
            Ok(info) => {
                self.air_quality = Some(info);
                self.air_quality_error = None;
            }
            Err(error) => {
                self.air_quality = None;
                self.air_quality_error = Some(error);
            }
        }
        vec![invalidate_bar()]
    }

    fn http_request(&mut self, kind: RequestKind, prefix: &str, url: String) -> Value {
        self.request_serial = self.request_serial.wrapping_add(1);
        let request_id = format!("{prefix}-{}", self.request_serial);
        self.active_request = Some((request_id.clone(), kind));
        self.loading = true;
        http_request(&request_id, url)
    }

    fn air_quality_request(&mut self, url: String) -> Value {
        self.request_serial = self.request_serial.wrapping_add(1);
        let request_id = format!("{AIR_QUALITY_REQUEST}-{}", self.request_serial);
        self.active_air_quality_request = Some(request_id.clone());
        self.air_quality_error = None;
        http_request(&request_id, url)
    }

    fn fail(&mut self, error: String) -> Vec<Value> {
        self.error = Some(error);
        vec![invalidate_bar()]
    }

    fn pill_view(&self) -> Value {
        let (icon, temperature, condition) = if let Some(snapshot) = &self.snapshot {
            (
                weather_icon(snapshot.weather_code, snapshot.is_day),
                format!("{:.0}{}", snapshot.temperature, snapshot.unit),
                weather_description(snapshot.weather_code),
            )
        } else if self.loading {
            ("", String::new(), "")
        } else if self.error.is_some() {
            ("warning", "Weather".into(), "")
        } else {
            ("cloud", "Weather".into(), "")
        };
        let mut children = vec![if self.loading {
            json!({
                "kind": "loading_indicator",
                "size": 24.0,
                "color": "on_surface_variant",
                "style": null
            })
        } else {
            json!({
                "kind": "icon",
                "name": icon,
                "size": 16.0,
                "style": {
                    "padding": null,
                    "margin": null,
                    "width": null,
                    "height": null,
                    "corner_radius": null,
                    "opacity": null,
                    "color": "on_surface_variant",
                    "background": null,
                    "flex_grow": null
                }
            })
        }];
        if !temperature.is_empty() {
            children.push(json!({
                "kind": "text",
                "content": temperature,
                "font_size": 13.0,
                "bold": true,
                "style": {
                    "padding": null,
                    "margin": null,
                    "width": null,
                    "height": null,
                    "corner_radius": null,
                    "opacity": null,
                    "color": "on_surface",
                    "background": null,
                    "flex_grow": null
                }
            }));
        }
        if self.settings.show_condition && !condition.is_empty() {
            children.push(json!({
                "kind": "text",
                "content": condition,
                "font_size": 12.0,
                "bold": false,
                "style": {
                    "padding": null,
                    "margin": null,
                    "width": null,
                    "height": null,
                    "corner_radius": null,
                    "opacity": 0.75,
                    "color": "on_surface_variant",
                    "background": null,
                    "flex_grow": null
                }
            }));
        }
        json!({
            "root": {
                "kind": "container",
                "direction": "row",
                "children": children,
                "style": null,
                "gap": 5.0,
                "align_items": "center"
            }
        })
    }

    /// Builds the `weather-menu` bar-menu card. Unlike `pill_view`, this always renders full
    /// prose rather than a single-icon fallback: a card is somewhere someone actually reads
    /// text, so failures get an actual reason instead of a generic glyph.
    fn card_view(&self) -> Value {
        let root = if self.loading && self.snapshot.is_none() {
            Self::card_loading_state()
        } else if let (true, Some(error)) = (self.snapshot.is_none(), &self.error) {
            Self::card_error_state(error)
        } else if let Some(snapshot) = &self.snapshot {
            let mut children = vec![self.card_hero(snapshot)];
            if !self.hourly.is_empty() {
                children.push(section_label("HOURLY FORECAST"));
                children.push(self.card_hourly_strip());
            }
            if !self.daily.is_empty() {
                children.push(section_label(&format!("{DAILY_DAYS}-DAY FORECAST")));
                children.push(self.card_daily_list());
            }
            children.push(section_label("DETAILS"));
            children.push(self.card_details_grid(snapshot));
            children.push(divider());
            children.push(self.card_air_quality());
            children.push(divider());
            children.push(self.card_footer());
            json!({
                "kind": "container",
                "direction": "column",
                "children": children,
                "gap": 14.0,
                "align_items": "stretch",
                "style": { "width": 320.0, "padding": 16.0 }
            })
        } else {
            Self::card_error_state("Set a weather location")
        };
        json!({ "root": root })
    }

    fn card_loading_state() -> Value {
        json!({
            "kind": "container",
            "direction": "column",
            "align_items": "center",
            "justify_content": "center",
            "gap": 10.0,
            "style": { "width": 320.0, "padding": 32.0 },
            "children": [
                { "kind": "loading_indicator", "size": 32.0, "style": { "color": "on_surface_variant" } },
                text_node("Loading weather…", 13.0, false, "on_surface_variant")
            ]
        })
    }

    fn card_error_state(error: &str) -> Value {
        let mut children = vec![
            icon_node("warning", 28.0, "error"),
            text_node(error, 13.0, false, "on_surface_variant"),
        ];
        if error == "Set a weather location" {
            children.push(text_node(
                "Add one in the Weather settings.",
                12.0,
                false,
                "on_surface_variant",
            ));
        }
        children.push(json!({
            "kind": "icon_button",
            "icon_name": "refresh",
            "event_id": "refresh",
            "style": { "color": "on_surface_variant" }
        }));
        json!({
            "kind": "container",
            "direction": "column",
            "align_items": "center",
            "justify_content": "center",
            "gap": 8.0,
            "style": { "width": 320.0, "padding": 32.0 },
            "children": children
        })
    }

    fn card_hero(&self, snapshot: &WeatherSnapshot) -> Value {
        let icon = weather_icon(snapshot.weather_code, snapshot.is_day);
        let temperature = format_temp(snapshot.temperature, &snapshot.unit);
        let condition = weather_description(snapshot.weather_code);
        let today_range = self.daily.first().map(|day| {
            format!(
                "H:{} L:{}",
                format_temp(day.high, &snapshot.unit),
                format_temp(day.low, &snapshot.unit)
            )
        });

        let mut text_column = vec![
            text_node(&temperature, 36.0, true, "on_surface"),
            text_node(condition, 13.0, false, "on_surface_variant"),
        ];
        if let Some(range) = today_range {
            text_column.push(text_node(&range, 12.0, false, "on_surface_variant"));
        }

        json!({
            "kind": "container",
            "direction": "row",
            "align_items": "center",
            "gap": 12.0,
            "children": [
                {
                    "kind": "container",
                    "direction": "row",
                    "align_items": "center",
                    "justify_content": "center",
                    "style": {
                        "width": 64.0,
                        "height": 64.0,
                        "corner_radius": 32.0,
                        "background": "primary"
                    },
                    "children": [icon_node(icon, 32.0, "on_primary")]
                },
                {
                    "kind": "container",
                    "direction": "column",
                    "gap": 2.0,
                    "style": { "flex_grow": 1.0 },
                    "children": text_column
                },
                {
                    "kind": "icon_button",
                    "icon_name": "refresh",
                    "event_id": "refresh",
                    "style": { "color": "on_surface_variant" }
                }
            ]
        })
    }

    fn card_hourly_strip(&self) -> Value {
        let tiles: Vec<Value> = self
            .hourly
            .iter()
            .map(|hour| {
                let mut children = vec![
                    text_node(&hour.label, 11.0, false, "on_surface_variant"),
                    icon_node(weather_icon(hour.weather_code, true), 20.0, "on_surface"),
                    text_node(&format!("{:.0}°", hour.temperature), 13.0, true, "on_surface"),
                ];
                if let Some(chance) = hour.precipitation_probability
                    && chance > 0.0
                {
                    children.push(text_node(&format!("{chance:.0}%"), 10.0, false, "primary"));
                }
                json!({
                    "kind": "container",
                    "direction": "column",
                    "align_items": "center",
                    "gap": 4.0,
                    "style": {
                        "width": 48.0,
                        "padding": 8.0,
                        "corner_radius": 12.0,
                        "background": "surface_container"
                    },
                    "children": children
                })
            })
            .collect();
        json!({
            "kind": "container",
            "direction": "row",
            "gap": 6.0,
            "style": { "width": 288.0, "overflow": "scroll" },
            "children": tiles
        })
    }

    fn card_daily_list(&self) -> Value {
        let week_high = self
            .daily
            .iter()
            .fold(f64::MIN, |max, day| max.max(day.high));
        let week_low = self
            .daily
            .iter()
            .fold(f64::MAX, |min, day| min.min(day.low));
        let span = (week_high - week_low).max(1.0);
        let unit = self
            .snapshot
            .as_ref()
            .map(|snapshot| snapshot.unit.as_str())
            .unwrap_or("°");

        let rows: Vec<Value> = self
            .daily
            .iter()
            .map(|day| {
                let fill = ((day.high - week_low) / span).clamp(0.05, 1.0) as f32;
                json!({
                    "kind": "container",
                    "direction": "row",
                    "align_items": "center",
                    "gap": 8.0,
                    "children": [
                        text_node(
                            &day.label,
                            13.0,
                            day.is_today,
                            if day.is_today { "on_surface" } else { "on_surface_variant" }
                        ),
                        icon_node(weather_icon(day.weather_code, true), 18.0, "on_surface_variant"),
                        {
                            "kind": "progress",
                            "value": fill,
                            "style": {
                                "flex_grow": 1.0,
                                "height": 6.0,
                                "corner_radius": 3.0,
                                "background": "surface_container",
                                "color": "primary"
                            }
                        },
                        text_node(&format_temp(day.low, unit), 12.0, false, "on_surface_variant"),
                        text_node(&format_temp(day.high, unit), 13.0, true, "on_surface")
                    ]
                })
            })
            .collect();
        json!({
            "kind": "container",
            "direction": "column",
            "gap": 8.0,
            "children": rows
        })
    }

    fn card_details_grid(&self, snapshot: &WeatherSnapshot) -> Value {
        let mut tiles = Vec::new();
        if let Some(feels_like) = snapshot.apparent_temperature {
            tiles.push(detail_tile(
                "thermostat",
                "Feels like",
                &format_temp(feels_like, &snapshot.unit),
            ));
        }
        if let Some(humidity) = snapshot.humidity {
            tiles.push(detail_tile("water_drop", "Humidity", &format!("{humidity:.0}%")));
        }
        if let Some(wind) = snapshot.wind_speed {
            tiles.push(detail_tile("air", "Wind", &format!("{wind:.0} km/h")));
        }
        if let Some(chance) = snapshot.precipitation_probability {
            tiles.push(detail_tile("umbrella", "Rain chance", &format!("{chance:.0}%")));
        }
        json!({
            "kind": "container",
            "direction": "grid",
            "columns": 2,
            "gap": 8.0,
            "children": tiles
        })
    }

    /// Always returns a section (never `None`) so the card's height doesn't jump once the
    /// air-quality request -- independent of, and typically a little slower than, the main
    /// forecast fetch -- actually resolves. A card that grows out from under itself moments
    /// after opening reads as broken, not "progressively loading".
    fn card_air_quality(&self) -> Value {
        let (status, status_color, fill, fill_color) = if let Some(info) = &self.air_quality {
            let color = if info.is_unhealthy() { "error" } else { "on_surface_variant" };
            let fill_color = if info.is_unhealthy() { "error" } else { "primary" };
            (
                format!("{} · {}", info.us_aqi, info.category()),
                color,
                (info.us_aqi as f32 / 300.0).clamp(0.02, 1.0),
                fill_color,
            )
        } else if self.air_quality_error.is_some() {
            ("Unavailable".to_owned(), "on_surface_variant", 0.0, "surface_container")
        } else {
            ("Checking…".to_owned(), "on_surface_variant", 0.0, "surface_container")
        };
        json!({
            "kind": "container",
            "direction": "column",
            "gap": 8.0,
            "children": [
                {
                    "kind": "container",
                    "direction": "row",
                    "align_items": "center",
                    "justify_content": "space_between",
                    "children": [
                        {
                            "kind": "container",
                            "direction": "row",
                            "align_items": "center",
                            "gap": 6.0,
                            "children": [
                                icon_node("air", 16.0, "on_surface_variant"),
                                text_node("Air Quality", 13.0, false, "on_surface")
                            ]
                        },
                        text_node(&status, 13.0, false, status_color)
                    ]
                },
                {
                    "kind": "progress",
                    "value": fill,
                    "style": {
                        "height": 6.0,
                        "corner_radius": 3.0,
                        "background": "surface_container",
                        "color": fill_color
                    }
                }
            ]
        })
    }

    fn card_footer(&self) -> Value {
        let label = if self.minutes_since_refresh == 0 {
            "Updated just now".to_owned()
        } else {
            format!("Updated {} min ago", self.minutes_since_refresh)
        };
        json!({
            "kind": "container",
            "direction": "row",
            "justify_content": "center",
            "children": [text_node(&label, 11.0, false, "on_surface_variant")]
        })
    }
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum Event {
    ContributionSettingsChanged {
        contribution_id: String,
        settings: Value,
    },
    TimerFired {
        name: String,
    },
    NetworkChanged {
        connected: bool,
    },
    HttpResponse {
        request_id: String,
        status: Option<u16>,
        body: String,
        error: Option<String>,
    },
    LocationResponse {
        #[serde(default)]
        latitude: Option<f64>,
        #[serde(default)]
        longitude: Option<f64>,
        #[allow(dead_code)]
        #[serde(default)]
        accuracy_meters: Option<f64>,
        #[allow(dead_code)]
        #[serde(default)]
        error: Option<String>,
    },
    Input {
        contribution_id: String,
        event_id: String,
    },
    BarMenuOpened {
        contribution_id: String,
    },
    BarMenuClosed {
        #[allow(dead_code)]
        contribution_id: String,
    },
    #[serde(other)]
    Other,
}

#[derive(Deserialize)]
struct GeocodingResponse {
    #[serde(default)]
    results: Vec<GeocodingResult>,
}

#[derive(Deserialize)]
struct GeocodingResult {
    latitude: f64,
    longitude: f64,
}

#[derive(Deserialize)]
struct ForecastResponse {
    current: CurrentWeather,
    #[serde(default)]
    current_units: CurrentUnits,
    #[serde(default)]
    hourly: Option<HourlyBlock>,
    #[serde(default)]
    daily: Option<DailyBlock>,
}

#[derive(Deserialize)]
struct CurrentWeather {
    temperature_2m: f64,
    weather_code: i32,
    is_day: i32,
    #[serde(default)]
    apparent_temperature: Option<f64>,
    #[serde(default)]
    relative_humidity_2m: Option<f64>,
    #[serde(default)]
    wind_speed_10m: Option<f64>,
}

#[derive(Default, Deserialize)]
struct CurrentUnits {
    temperature_2m: Option<String>,
}

/// Open-Meteo returns each forecast block as parallel arrays (one array per field, all the
/// same length, indexed by hour/day) rather than an array of per-hour/per-day objects.
#[derive(Default, Deserialize)]
struct HourlyBlock {
    #[serde(default)]
    time: Vec<String>,
    #[serde(default)]
    temperature_2m: Vec<f64>,
    #[serde(default)]
    weather_code: Vec<i32>,
    #[serde(default)]
    precipitation_probability: Vec<f64>,
}

#[derive(Default, Deserialize)]
struct DailyBlock {
    #[serde(default)]
    time: Vec<String>,
    #[serde(default)]
    temperature_2m_max: Vec<f64>,
    #[serde(default)]
    temperature_2m_min: Vec<f64>,
    #[serde(default)]
    weather_code: Vec<i32>,
}

fn parse_location(body: &str) -> Result<Location, String> {
    let response: GeocodingResponse = serde_json::from_str(body)
        .map_err(|error| format!("invalid location response: {error}"))?;
    let result = response
        .results
        .into_iter()
        .next()
        .ok_or_else(|| "location was not found".to_owned())?;
    Ok(Location {
        latitude: result.latitude,
        longitude: result.longitude,
    })
}

#[derive(Deserialize)]
struct IpLocationResponse {
    success: bool,
    latitude: f64,
    longitude: f64,
    #[serde(default)]
    message: Option<String>,
}

fn parse_ip_location(body: &str) -> Result<Location, String> {
    let response: IpLocationResponse = serde_json::from_str(body)
        .map_err(|error| format!("invalid ip location response: {error}"))?;
    if !response.success {
        return Err(response
            .message
            .unwrap_or_else(|| "IP geolocation failed".into()));
    }
    Ok(Location {
        latitude: response.latitude,
        longitude: response.longitude,
    })
}

struct ParsedForecast {
    snapshot: WeatherSnapshot,
    hourly: Vec<HourlyEntry>,
    daily: Vec<DailyEntry>,
}

fn parse_forecast(body: &str, unit: TemperatureUnit) -> Result<ParsedForecast, String> {
    let response: ForecastResponse = serde_json::from_str(body)
        .map_err(|error| format!("invalid forecast response: {error}"))?;

    let precipitation_probability = response
        .hourly
        .as_ref()
        .and_then(|hourly| hourly.precipitation_probability.first())
        .copied();

    let snapshot = WeatherSnapshot {
        temperature: response.current.temperature_2m,
        unit: response
            .current_units
            .temperature_2m
            .unwrap_or_else(|| unit.fallback_symbol().into()),
        weather_code: response.current.weather_code,
        is_day: response.current.is_day != 0,
        apparent_temperature: response.current.apparent_temperature,
        humidity: response.current.relative_humidity_2m,
        wind_speed: response.current.wind_speed_10m,
        precipitation_probability,
    };

    let hourly = response
        .hourly
        .map(|block| {
            block
                .time
                .iter()
                .zip(block.temperature_2m.iter())
                .zip(block.weather_code.iter())
                .enumerate()
                .take(HOURLY_HOURS)
                .map(|(index, ((time, temperature), weather_code))| HourlyEntry {
                    label: hour_label(time, index == 0),
                    temperature: *temperature,
                    weather_code: *weather_code,
                    precipitation_probability: block.precipitation_probability.get(index).copied(),
                })
                .collect()
        })
        .unwrap_or_default();

    let daily = response
        .daily
        .map(|block| {
            block
                .time
                .iter()
                .zip(block.temperature_2m_max.iter())
                .zip(block.temperature_2m_min.iter())
                .zip(block.weather_code.iter())
                .enumerate()
                .take(DAILY_DAYS)
                .map(|(index, (((date, high), low), weather_code))| DailyEntry {
                    label: if index == 0 {
                        "Today".to_owned()
                    } else {
                        weekday_abbrev(date)
                    },
                    is_today: index == 0,
                    high: *high,
                    low: *low,
                    weather_code: *weather_code,
                })
                .collect()
        })
        .unwrap_or_default();

    Ok(ParsedForecast {
        snapshot,
        hourly,
        daily,
    })
}

/// Formats an Open-Meteo hourly timestamp (`"2026-08-22T14:00"`, always this exact shape
/// once `timezone=auto` is set) as a short 12-hour label, e.g. `"2 PM"`. The first entry is
/// always the current hour, shown as "Now" to match how every reference weather app labels it.
fn hour_label(timestamp: &str, is_first: bool) -> String {
    if is_first {
        return "Now".to_owned();
    }
    let Some(hour_str) = timestamp.get(11..13) else {
        return timestamp.to_owned();
    };
    let Ok(hour) = hour_str.parse::<u32>() else {
        return timestamp.to_owned();
    };
    let period = if hour < 12 { "AM" } else { "PM" };
    let hour12 = match hour % 12 {
        0 => 12,
        other => other,
    };
    format!("{hour12} {period}")
}

/// Computes the weekday name for an Open-Meteo date (`"2026-08-22"`) using Sakamoto's
/// algorithm -- no calendar/date-time dependency needed for a lookup this small.
fn weekday_abbrev(date: &str) -> String {
    const NAMES: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
    const OFFSETS: [i32; 12] = [0, 3, 2, 5, 0, 3, 5, 1, 4, 6, 2, 4];
    let parts: Vec<&str> = date.split('-').collect();
    let (Some(year), Some(month), Some(day)) = (
        parts.first().and_then(|value| value.parse::<i32>().ok()),
        parts.get(1).and_then(|value| value.parse::<i32>().ok()),
        parts.get(2).and_then(|value| value.parse::<i32>().ok()),
    ) else {
        return date.to_owned();
    };
    let adjusted_year = if month < 3 { year - 1 } else { year };
    let weekday = (adjusted_year
        + adjusted_year / 4
        - adjusted_year / 100
        + adjusted_year / 400
        + OFFSETS[(month - 1) as usize]
        + day)
        .rem_euclid(7);
    NAMES[weekday as usize].to_owned()
}

#[derive(Deserialize)]
struct AirQualityResponse {
    current: AirQualityCurrent,
}

#[derive(Deserialize)]
struct AirQualityCurrent {
    #[serde(default)]
    us_aqi: Option<f64>,
}

fn parse_air_quality(body: &str) -> Result<AirQualityInfo, String> {
    let response: AirQualityResponse = serde_json::from_str(body)
        .map_err(|error| format!("invalid air quality response: {error}"))?;
    let us_aqi = response
        .current
        .us_aqi
        .ok_or_else(|| "air quality unavailable for this location".to_owned())?;
    Ok(AirQualityInfo {
        us_aqi: us_aqi.round() as i32,
    })
}

fn http_request(request_id: &str, url: String) -> Value {
    json!({
        "kind": "http_request",
        "request_id": request_id,
        "url": url,
        "method": "GET"
    })
}

fn invalidate_bar() -> Value {
    json!({
        "kind": "invalidate_view",
        "contribution_id": "bar"
    })
}

fn encode_query(value: &str) -> String {
    let mut encoded = String::new();
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            encoded.push(byte as char);
        } else {
            use std::fmt::Write as _;
            let _ = write!(encoded, "%{byte:02X}");
        }
    }
    encoded
}

fn weather_icon(code: i32, is_day: bool) -> &'static str {
    match code {
        0 => {
            if is_day {
                "clear_day"
            } else {
                "bedtime"
            }
        }
        1 | 2 => {
            if is_day {
                "partly_cloudy_day"
            } else {
                "partly_cloudy_night"
            }
        }
        3 => "cloud",
        45 | 48 => "foggy",
        51..=55 => "rainy_light",
        56..=57 | 66..=67 => "rainy_snow",
        61..=63 | 80..=81 => "rainy",
        65 | 82 => "rainy_heavy",
        71..=77 => "weather_snowy",
        85..=86 => "snowing_heavy",
        95 => "thunderstorm",
        96 | 99 => "weather_hail",
        _ => "cloud_alert",
    }
}

fn weather_description(code: i32) -> &'static str {
    match code {
        0 => "Clear",
        1 => "Mostly clear",
        2 => "Partly cloudy",
        3 => "Overcast",
        45 | 48 => "Fog",
        51..=67 => "Drizzle",
        71..=77 => "Snow",
        80..=82 => "Showers",
        85..=86 => "Snow showers",
        95..=99 => "Thunderstorm",
        _ => "Weather",
    }
}

fn format_temp(value: f64, unit: &str) -> String {
    format!("{value:.0}{unit}")
}

fn text_node(content: &str, size: f32, bold: bool, color: &str) -> Value {
    json!({
        "kind": "text",
        "content": content,
        "font_size": size,
        "bold": bold,
        "style": { "color": color }
    })
}

fn icon_node(name: &str, size: f32, color: &str) -> Value {
    json!({
        "kind": "icon",
        "name": name,
        "size": size,
        "style": { "color": color }
    })
}

fn section_label(label: &str) -> Value {
    text_node(label, 11.0, true, "on_surface_variant")
}

fn divider() -> Value {
    json!({ "kind": "divider" })
}

fn detail_tile(icon: &str, label: &str, value: &str) -> Value {
    json!({
        "kind": "container",
        "direction": "column",
        "gap": 4.0,
        "style": { "padding": 12.0, "corner_radius": 12.0, "background": "surface_container" },
        "children": [
            {
                "kind": "container",
                "direction": "row",
                "align_items": "center",
                "gap": 4.0,
                "children": [
                    icon_node(icon, 14.0, "on_surface_variant"),
                    text_node(label, 11.0, false, "on_surface_variant")
                ]
            },
            text_node(value, 15.0, true, "on_surface")
        ]
    })
}

#[cfg(target_arch = "wasm32")]
mod guest {
    use super::{Event, WeatherState};
    use std::cell::RefCell;

    use serde_json::Value;
    use shilpo_ext_sdk::bindings::Guest;
    use shilpo_ext_sdk::bindings::shilpo::extension::{events, http, location, types, view};

    thread_local! {
        static STATE: RefCell<WeatherState> = RefCell::new(WeatherState::default());
    }

    /// `ContributionSettingsChanged` carries the settings page's payload as an opaque
    /// `data-value`, not JSON directly -- the host encodes it as either raw bytes or a
    /// JSON-encoded text string (see `org.shilpo.wallpaper`'s identical `settings_from_value`).
    fn settings_from_value(value: types::DataValue) -> Value {
        let bytes = match value {
            types::DataValue::BytesValue(bytes) => bytes,
            types::DataValue::TextValue(text) => text.into_bytes(),
            _ => return Value::Null,
        };
        serde_json::from_slice(&bytes).unwrap_or(Value::Null)
    }

    /// Translates a WIT `extension-event` into `WeatherState`'s internal, JSON-shaped
    /// `Event` -- the event/effect split lets `WeatherState`'s logic (and its unit tests)
    /// stay independent of the WASM component boundary entirely.
    fn convert_event(event: events::ExtensionEvent) -> Option<Event> {
        match event {
            events::ExtensionEvent::ContributionSettingsChanged(e) => {
                Some(Event::ContributionSettingsChanged {
                    contribution_id: e.contribution_id,
                    settings: settings_from_value(e.settings),
                })
            }
            events::ExtensionEvent::TimerFired(e) => Some(Event::TimerFired { name: e.name }),
            events::ExtensionEvent::NetworkChanged(e) => Some(Event::NetworkChanged {
                connected: e.connected,
            }),
            events::ExtensionEvent::HttpResponse(e) => Some(Event::HttpResponse {
                request_id: e.request_id,
                status: e.status,
                body: e.body,
                error: e.error,
            }),
            events::ExtensionEvent::LocationResponse(e) => Some(Event::LocationResponse {
                latitude: e.latitude,
                longitude: e.longitude,
                accuracy_meters: e.accuracy_meters,
                error: e.error,
            }),
            events::ExtensionEvent::Input(e) => Some(Event::Input {
                contribution_id: e.contribution_id,
                event_id: e.event_id,
            }),
            events::ExtensionEvent::BarMenuOpened(e) => Some(Event::BarMenuOpened {
                contribution_id: e.contribution_id,
            }),
            events::ExtensionEvent::BarMenuClosed(e) => Some(Event::BarMenuClosed {
                contribution_id: e.contribution_id,
            }),
            _ => None,
        }
    }

    /// Performs the host imports `WeatherState` requested. There is no "invalidate view"
    /// host call in the WIT contract -- the shell re-invokes `view()` on its own render
    /// cadence, so a state mutation alone is enough for a change to eventually show up.
    fn apply_effects(effects: Vec<Value>) {
        for effect in effects {
            match effect.get("kind").and_then(Value::as_str) {
                Some("location_read") => {
                    let _ = location::read();
                }
                Some("http_request") => {
                    let request_id = effect
                        .get("request_id")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string();
                    let url = effect
                        .get("url")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string();
                    let _ = http::request(&http::HttpRequest {
                        request_id,
                        url,
                        method: "GET".into(),
                        headers: Vec::new(),
                        body: None,
                        deadline: None,
                    });
                }
                _ => {}
            }
        }
    }

    fn parse_style(value: &Value) -> Option<view::ViewStyle> {
        let color_token = |name: &str| -> Option<view::SemanticColorToken> {
            match name {
                "primary" => Some(view::SemanticColorToken::Primary),
                "on_primary" | "on-primary" => Some(view::SemanticColorToken::OnPrimary),
                "secondary" => Some(view::SemanticColorToken::Secondary),
                "surface" => Some(view::SemanticColorToken::Surface),
                "surface_container" | "surface-container" => {
                    Some(view::SemanticColorToken::SurfaceContainer)
                }
                "on_surface" | "on-surface" => Some(view::SemanticColorToken::OnSurface),
                "on_surface_variant" | "on-surface-variant" => {
                    Some(view::SemanticColorToken::OnSurfaceVariant)
                }
                "outline" => Some(view::SemanticColorToken::Outline),
                "error" => Some(view::SemanticColorToken::Error),
                _ => None,
            }
        };
        let as_f32 = |key: &str| value.get(key).and_then(Value::as_f64).map(|v| v as f32);
        Some(view::ViewStyle {
            padding: as_f32("padding"),
            margin: as_f32("margin"),
            width: as_f32("width"),
            height: as_f32("height"),
            corner_radius: as_f32("corner_radius"),
            opacity: as_f32("opacity"),
            color: value.get("color").and_then(Value::as_str).and_then(color_token),
            background: value
                .get("background")
                .and_then(Value::as_str)
                .and_then(color_token),
            flex_grow: as_f32("flex_grow"),
            border_width: None,
            border_color: None,
            min_width: None,
            max_width: None,
            min_height: None,
            max_height: None,
            overflow: value.get("overflow").and_then(Value::as_str).and_then(|name| {
                match name {
                    "visible" => Some(view::Overflow::Visible),
                    "hidden" => Some(view::Overflow::Hidden),
                    "scroll" => Some(view::Overflow::Scroll),
                    _ => None,
                }
            }),
        })
    }

    fn parse_alignment(name: &str) -> Option<view::Alignment> {
        match name {
            "start" => Some(view::Alignment::Start),
            "center" => Some(view::Alignment::Center),
            "end" => Some(view::Alignment::End),
            "stretch" => Some(view::Alignment::Stretch),
            _ => None,
        }
    }

    fn parse_justification(name: &str) -> Option<view::Justification> {
        match name {
            "start" => Some(view::Justification::Start),
            "center" => Some(view::Justification::Center),
            "end" => Some(view::Justification::End),
            "space_between" | "space-between" => Some(view::Justification::SpaceBetween),
            "space_around" | "space-around" => Some(view::Justification::SpaceAround),
            _ => None,
        }
    }

    /// `WeatherState::view()` builds a nested JSON tree with inline children; `view-tree` is a
    /// flat arena addressed by index (`container-node.children: list<u32>`), so each node is
    /// appended to `nodes` only after its own children have been (post-order), and the parent
    /// stores their indices.
    fn build_node(nodes: &mut Vec<view::ViewNode>, value: &Value) -> u32 {
        let style = value.get("style").and_then(parse_style);
        let node = match value.get("kind").and_then(Value::as_str) {
            Some("container") => {
                let children = value
                    .get("children")
                    .and_then(Value::as_array)
                    .map(|items| items.iter().map(|child| build_node(nodes, child)).collect())
                    .unwrap_or_default();
                let direction = match value.get("direction").and_then(Value::as_str) {
                    Some("column") => view::ContainerDirection::Column,
                    Some("stack") => view::ContainerDirection::Stack,
                    Some("grid") => view::ContainerDirection::Grid(
                        value.get("columns").and_then(Value::as_u64).unwrap_or(2) as u16,
                    ),
                    _ => view::ContainerDirection::Row,
                };
                view::ViewNode::Container(view::ContainerNode {
                    direction,
                    children,
                    style,
                    gap: value.get("gap").and_then(Value::as_f64).map(|v| v as f32),
                    align_items: value
                        .get("align_items")
                        .and_then(Value::as_str)
                        .and_then(parse_alignment),
                    justify_content: value
                        .get("justify_content")
                        .and_then(Value::as_str)
                        .and_then(parse_justification),
                    wrap: false,
                    event_id: value
                        .get("event_id")
                        .and_then(Value::as_str)
                        .map(str::to_string),
                })
            }
            Some("text") => view::ViewNode::Text(view::TextNode {
                content: value
                    .get("content")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
                font_size: value.get("font_size").and_then(Value::as_f64).map(|v| v as f32),
                bold: value.get("bold").and_then(Value::as_bool),
                style,
            }),
            Some("icon") => view::ViewNode::Icon(view::IconNode {
                name: value
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
                size: value.get("size").and_then(Value::as_f64).map(|v| v as f32),
                style,
            }),
            Some("loading_indicator") => {
                view::ViewNode::LoadingIndicator(view::LoadingIndicatorNode {
                    size: value.get("size").and_then(Value::as_f64).map(|v| v as f32),
                    color: None,
                    style,
                })
            }
            Some("icon_button") => view::ViewNode::IconButton(view::IconButtonNode {
                icon_name: value
                    .get("icon_name")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
                event_id: value
                    .get("event_id")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
                style,
            }),
            Some("badge") => view::ViewNode::Badge(view::BadgeNode {
                label: value
                    .get("label")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
                style,
            }),
            Some("progress") => view::ViewNode::Progress(view::ProgressNode {
                value: value.get("value").and_then(Value::as_f64).map(|v| v as f32).unwrap_or(0.0),
                style,
            }),
            Some("divider") => view::ViewNode::Divider,
            _ => view::ViewNode::Spacer(view::SpacerNode { size: Some(0.0) }),
        };
        nodes.push(node);
        (nodes.len() - 1) as u32
    }

    fn build_view_tree(value: &Value) -> view::ViewTree {
        let mut nodes = Vec::new();
        let root = build_node(&mut nodes, value.get("root").unwrap_or(value));
        view::ViewTree { nodes, root }
    }

    struct WeatherExtension;

    impl Guest for WeatherExtension {
        fn activate(_activation: types::Activation) -> Result<(), types::Error> {
            Ok(())
        }

        fn deactivate(_reason: types::DeactivateReason) -> Result<(), types::Error> {
            Ok(())
        }

        fn on_event(event: events::ExtensionEvent) -> Result<(), types::Error> {
            if let Some(event) = convert_event(event) {
                let effects = STATE.with(|state| state.borrow_mut().handle_event(event));
                apply_effects(effects);
            }
            Ok(())
        }

        fn view(contribution_id: String) -> Result<Option<view::ViewTree>, types::Error> {
            let value = match contribution_id.as_str() {
                "bar" => STATE.with(|state| state.borrow().pill_view()),
                "weather-menu" => STATE.with(|state| state.borrow().card_view()),
                _ => return Ok(None),
            };
            Ok(Some(build_view_tree(&value)))
        }

        fn search(
            _contribution_id: String,
            _request: types::SearchRequest,
        ) -> Result<Vec<types::SearchCandidate>, types::Error> {
            Ok(Vec::new())
        }
    }

    shilpo_ext_sdk::bindings::export!(WeatherExtension with_types_in shilpo_ext_sdk::bindings::generated);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings(location: &str) -> Event {
        Event::ContributionSettingsChanged {
            contribution_id: "bar".into(),
            settings: json!({
                "location_mode": "manual",
                "location": location,
                "temperature_unit": "celsius",
                "refresh_minutes": 30,
                "show_condition": true
            }),
        }
    }

    #[test]
    fn automatic_mode_emits_location_read_and_handles_location_response() {
        let mut state = WeatherState::default();
        let effects = state.handle_event(Event::ContributionSettingsChanged {
            contribution_id: "bar".into(),
            settings: json!({
                "location_mode": "automatic"
            }),
        });
        assert_eq!(effects, vec![json!({ "kind": "location_read" })]);

        let effects = state.handle_event(Event::LocationResponse {
            latitude: Some(22.5726),
            longitude: Some(88.3639),
            accuracy_meters: Some(500.0),
            error: None,
        });
        let forecast_request = effects[0]["request_id"].as_str().unwrap().to_owned();
        assert!(forecast_request.starts_with(FORECAST_REQUEST));
        assert!(
            effects[0]["url"]
                .as_str()
                .unwrap()
                .contains("latitude=22.5726")
        );
    }

    #[test]
    fn ip_mode_fetches_ip_geocoding() {
        let mut state = WeatherState::default();
        let effects = state.handle_event(Event::ContributionSettingsChanged {
            contribution_id: "bar".into(),
            settings: json!({
                "location_mode": "ip"
            }),
        });
        let ip_request = effects[0]["request_id"].as_str().unwrap().to_owned();
        assert!(ip_request.starts_with(IP_GEOCODE_REQUEST));
        assert!(effects[0]["url"].as_str().unwrap().contains("ipwho.is"));

        let effects = state.handle_event(Event::HttpResponse {
            request_id: ip_request,
            status: Some(200),
            body: json!({
                "success": true,
                "latitude": 22.5726,
                "longitude": 88.3639
            })
            .to_string(),
            error: None,
        });
        let forecast_request = effects[0]["request_id"].as_str().unwrap().to_owned();
        assert!(forecast_request.starts_with(FORECAST_REQUEST));
        assert!(
            effects[0]["url"]
                .as_str()
                .unwrap()
                .contains("latitude=22.5726")
        );
    }

    #[test]
    fn city_settings_geocode_then_fetch_forecast() {
        let mut state = WeatherState::default();
        let effects = state.handle_event(settings("Kolkata"));
        let geocode_request = effects[0]["request_id"].as_str().unwrap().to_owned();
        assert!(geocode_request.starts_with(GEOCODE_REQUEST));
        assert!(effects[0]["url"].as_str().unwrap().contains("Kolkata"));
        assert!(state.pill_view().to_string().contains("loading_indicator"));

        let effects = state.handle_event(Event::HttpResponse {
            request_id: geocode_request,
            status: Some(200),
            body: json!({
                "results": [{
                    "name": "Kolkata",
                    "latitude": 22.5726,
                    "longitude": 88.3639,
                    "country": "India",
                    "admin1": "West Bengal"
                }]
            })
            .to_string(),
            error: None,
        });
        let forecast_request = effects[0]["request_id"].as_str().unwrap().to_owned();
        assert!(forecast_request.starts_with(FORECAST_REQUEST));
        assert!(
            effects[0]["url"]
                .as_str()
                .unwrap()
                .contains("latitude=22.5726")
        );

        let effects = state.handle_event(Event::HttpResponse {
            request_id: forecast_request,
            status: Some(200),
            body: json!({
                "current": {
                    "temperature_2m": 29.4,
                    "weather_code": 0,
                    "is_day": 1
                },
                "current_units": {
                    "temperature_2m": "°C"
                }
            })
            .to_string(),
            error: None,
        });
        assert_eq!(effects, vec![invalidate_bar()]);
        let view = state.pill_view().to_string();
        assert!(view.contains("29°C"));
        assert!(view.contains("Clear"));
    }

    #[test]
    fn coordinates_skip_geocoding() {
        let mut state = WeatherState::default();
        let effects = state.handle_event(Event::ContributionSettingsChanged {
            contribution_id: "bar".into(),
            settings: json!({
                "location_mode": "manual",
                "location": "Kolkata",
                "latitude": 22.5726,
                "longitude": 88.3639
            }),
        });
        assert!(
            effects[0]["request_id"]
                .as_str()
                .unwrap()
                .starts_with(FORECAST_REQUEST)
        );
    }

    #[test]
    fn refresh_interval_is_clamped_and_tick_driven() {
        let mut state = WeatherState::default();
        let _ = state.handle_event(Event::ContributionSettingsChanged {
            contribution_id: "bar".into(),
            settings: json!({
                "location_mode": "manual",
                "latitude": 1.0,
                "longitude": 2.0,
                "refresh_minutes": 1
            }),
        });
        state.loading = false;
        state.minutes_since_refresh = 14;
        let effects = state.handle_event(Event::TimerFired {
            name: "minute".into(),
        });
        assert!(
            effects[0]["request_id"]
                .as_str()
                .unwrap()
                .starts_with(FORECAST_REQUEST)
        );
    }

    #[test]
    fn stale_responses_do_not_replace_newer_settings() {
        let mut state = WeatherState::default();
        let first = state.handle_event(settings("Kolkata"))[0]["request_id"]
            .as_str()
            .unwrap()
            .to_owned();
        let second = state.handle_event(settings("London"))[0]["request_id"]
            .as_str()
            .unwrap()
            .to_owned();

        assert_ne!(first, second);
        let effects = state.handle_event(Event::HttpResponse {
            request_id: first,
            status: Some(200),
            body: json!({
                "results": [{"latitude": 22.5726, "longitude": 88.3639}]
            })
            .to_string(),
            error: None,
        });
        assert!(effects.is_empty());
        assert!(state.location.is_none());
        assert_eq!(
            state.active_request.as_ref().map(|(id, _)| id.as_str()),
            Some(second.as_str())
        );
    }

    #[test]
    fn weather_codes_have_stable_fallbacks() {
        assert_eq!(weather_icon(0, true), "clear_day");
        assert_eq!(weather_icon(0, false), "bedtime");
        assert_eq!(weather_icon(53, true), "rainy_light");
        assert_eq!(weather_icon(63, true), "rainy");
        assert_eq!(weather_icon(95, true), "thunderstorm");
        assert_eq!(weather_description(95), "Thunderstorm");
        assert_eq!(weather_icon(999, true), "cloud_alert");
        assert_eq!(weather_description(999), "Weather");
    }

    #[test]
    fn query_values_are_percent_encoded() {
        assert_eq!(encode_query("São Paulo"), "S%C3%A3o%20Paulo");
    }

    #[test]
    fn weekday_abbrev_matches_known_dates() {
        // 2026-08-22 is a Saturday; 2000-01-01 (a well-known reference date) is a Saturday too.
        assert_eq!(weekday_abbrev("2026-08-22"), "Sat");
        assert_eq!(weekday_abbrev("2000-01-01"), "Sat");
        assert_eq!(weekday_abbrev("2026-08-24"), "Mon");
    }

    fn forecast_body_with_hourly_and_daily() -> String {
        json!({
            "current": {
                "temperature_2m": 29.4,
                "weather_code": 0,
                "is_day": 1,
                "apparent_temperature": 31.0,
                "relative_humidity_2m": 64.0,
                "wind_speed_10m": 18.0
            },
            "current_units": { "temperature_2m": "°C" },
            "hourly": {
                "time": ["2026-08-22T14:00", "2026-08-22T15:00", "2026-08-22T16:00",
                         "2026-08-22T17:00", "2026-08-22T18:00", "2026-08-22T19:00",
                         "2026-08-22T20:00", "2026-08-22T21:00", "2026-08-22T22:00"],
                "temperature_2m": [29.4, 28.0, 27.0, 26.0, 25.0, 24.0, 23.0, 22.0, 21.0],
                "weather_code": [0, 1, 1, 2, 2, 3, 3, 3, 3],
                "precipitation_probability": [10, 20, 30, 40, 50, 0, 0, 0, 0]
            },
            "daily": {
                "time": ["2026-08-22", "2026-08-23", "2026-08-24", "2026-08-25",
                         "2026-08-26", "2026-08-27", "2026-08-28"],
                "temperature_2m_max": [29.0, 28.0, 27.0, 26.0, 28.0, 29.0, 30.0],
                "temperature_2m_min": [21.0, 21.0, 20.0, 19.0, 20.0, 21.0, 22.0],
                "weather_code": [0, 1, 2, 3, 1, 0, 0]
            }
        })
        .to_string()
    }

    #[test]
    fn hourly_and_daily_forecast_are_parsed_and_windowed() {
        let parsed = parse_forecast(&forecast_body_with_hourly_and_daily(), TemperatureUnit::Celsius)
            .expect("forecast parses");

        assert_eq!(parsed.hourly.len(), HOURLY_HOURS);
        assert_eq!(parsed.hourly[0].label, "Now");
        assert_eq!(parsed.hourly[1].label, "3 PM");
        assert_eq!(parsed.hourly[0].precipitation_probability, Some(10.0));

        assert_eq!(parsed.daily.len(), DAILY_DAYS);
        assert_eq!(parsed.daily[0].label, "Today");
        assert!(parsed.daily[0].is_today);
        assert_eq!(parsed.daily[1].label, "Sun");
        assert!(!parsed.daily[1].is_today);

        assert_eq!(parsed.snapshot.apparent_temperature, Some(31.0));
        assert_eq!(parsed.snapshot.humidity, Some(64.0));
        assert_eq!(parsed.snapshot.wind_speed, Some(18.0));
    }

    fn state_with_forecast_loaded() -> WeatherState {
        let mut state = WeatherState::default();
        let effects = state.handle_event(Event::ContributionSettingsChanged {
            contribution_id: "bar".into(),
            settings: json!({ "location_mode": "manual", "latitude": 22.5726, "longitude": 88.3639 }),
        });
        let forecast_request = effects[0]["request_id"].as_str().unwrap().to_owned();
        state.handle_event(Event::HttpResponse {
            request_id: forecast_request,
            status: Some(200),
            body: forecast_body_with_hourly_and_daily(),
            error: None,
        });
        state
    }

    #[test]
    fn air_quality_succeeds_independently_of_forecast() {
        let mut state = state_with_forecast_loaded();
        let aqi_request = state.active_air_quality_request.clone().unwrap();
        state.handle_event(Event::HttpResponse {
            request_id: aqi_request,
            status: Some(200),
            body: json!({ "current": { "us_aqi": 83 } }).to_string(),
            error: None,
        });
        let info = state.air_quality.expect("air quality set");
        assert_eq!(info.us_aqi, 83);
        assert_eq!(info.category(), "Moderate");
        assert!(!info.is_unhealthy());
        assert!(state.air_quality_error.is_none());
    }

    #[test]
    fn air_quality_failure_does_not_affect_main_forecast_state() {
        let mut state = state_with_forecast_loaded();
        assert!(state.snapshot.is_some());
        let aqi_request = state.active_air_quality_request.clone().unwrap();
        state.handle_event(Event::HttpResponse {
            request_id: aqi_request,
            status: Some(503),
            body: String::new(),
            error: None,
        });
        assert!(state.air_quality.is_none());
        assert!(state.air_quality_error.is_some());
        // The main forecast must be completely unaffected by an independent AQI failure.
        assert!(state.snapshot.is_some());
        assert!(state.error.is_none());
    }

    #[test]
    fn card_view_renders_hero_hourly_daily_details_and_footer() {
        let mut state = state_with_forecast_loaded();
        let aqi_request = state.active_air_quality_request.clone().unwrap();
        state.handle_event(Event::HttpResponse {
            request_id: aqi_request,
            status: Some(200),
            body: json!({ "current": { "us_aqi": 150 } }).to_string(),
            error: None,
        });

        let card = state.card_view().to_string();
        assert!(card.contains("29°C"));
        assert!(card.contains("HOURLY FORECAST"));
        assert!(card.contains(&format!("{DAILY_DAYS}-DAY FORECAST")));
        assert!(card.contains("DETAILS"));
        assert!(card.contains("Feels like"));
        assert!(card.contains("Air Quality"));
        assert!(card.contains("Unhealthy"));
        assert!(card.contains("Updated just now"));
    }

    #[test]
    fn card_view_shows_actionable_error_when_no_location_set() {
        let mut state = WeatherState::default();
        state.handle_event(Event::ContributionSettingsChanged {
            contribution_id: "bar".into(),
            settings: json!({ "location_mode": "manual" }),
        });
        let card = state.card_view().to_string();
        assert!(card.contains("Set a weather location"));
        assert!(card.contains("Add one in the Weather settings."));
        assert!(card.contains("\"event_id\":\"refresh\""));
    }

    /// A card that grows the moment its independent, slightly-slower air-quality request
    /// resolves reads as broken rather than "still loading" -- the air-quality section must
    /// keep the exact same shape whether that data has arrived, failed, or is still in
    /// flight, so opening the card is never followed by a surprise resize.
    #[test]
    fn air_quality_section_keeps_stable_shape_before_data_arrives() {
        let state = state_with_forecast_loaded();
        assert!(state.air_quality.is_none());
        assert!(state.air_quality_error.is_none());
        let card = state.card_view().to_string();
        assert!(card.contains("Air Quality"));
        assert!(card.contains("Checking…"));
        assert!(card.contains("\"kind\":\"progress\""));
    }
}
