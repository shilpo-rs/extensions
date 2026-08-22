#![cfg_attr(not(any(target_arch = "wasm32", test)), allow(dead_code))]

use serde::Deserialize;
use serde_json::{Value, json};

const GEOCODE_REQUEST: &str = "weather-geocode";
const IP_GEOCODE_REQUEST: &str = "weather-ip-geocode";
const FORECAST_REQUEST: &str = "weather-forecast";
const AIR_QUALITY_REQUEST: &str = "weather-air-quality";
const LOCATION_LOOKUP_REQUEST: &str = "weather-location-lookup";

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
    /// IANA timezone from the forecast response (e.g. "Asia/Kolkata"), used to derive a
    /// human-readable location label for automatic/IP location modes, which have no city
    /// name of their own -- only coordinates. Manual mode uses `settings.location` directly
    /// instead, since that is already the exact name the user typed.
    timezone: Option<String>,
    /// City name resolved for coordinate-only location modes (Automatic via reverse
    /// geocoding, IP via the geolocation provider's own city field). Takes priority over
    /// `timezone`-derived guessing whenever present; Manual mode never needs this since
    /// `settings.location` already carries the exact name the user typed.
    location_city: Option<String>,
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
    active_location_lookup_request: Option<String>,
    /// Tracks whether the weather-menu card is currently open, so the bar pill can recolor
    /// itself as a matched icon/background pair while it is -- the extension palette now
    /// mirrors the full Material role set, so this no longer needs a host-drawn highlight.
    is_menu_open: bool,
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
                    self.location_city = None;
                    self.timezone = None;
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
                self.is_menu_open = true;
                if !self.loading
                    && (self.snapshot.is_none()
                        || self.minutes_since_refresh >= self.settings.refresh_minutes)
                {
                    self.start_refresh()
                } else {
                    Vec::new()
                }
            }
            Event::BarMenuClosed { contribution_id } if contribution_id == "weather-menu" => {
                self.is_menu_open = false;
                Vec::new()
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
        let latitude = location.latitude;
        let longitude = location.longitude;
        let forecast_url = format!(
            "https://api.open-meteo.com/v1/forecast?latitude={:.4}&longitude={:.4}\
             &current=temperature_2m,weather_code,is_day,apparent_temperature,relative_humidity_2m,wind_speed_10m\
             &hourly=temperature_2m,weather_code,precipitation_probability\
             &daily=temperature_2m_max,temperature_2m_min,weather_code\
             &forecast_days={}&timezone=auto&temperature_unit={}",
            latitude,
            longitude,
            DAILY_DAYS,
            self.settings.temperature_unit.query_value()
        );
        let aqi_url = format!(
            "https://air-quality-api.open-meteo.com/v1/air-quality?latitude={:.4}&longitude={:.4}&current=us_aqi",
            latitude, longitude
        );
        let mut effects = vec![
            self.http_request(RequestKind::Forecast, FORECAST_REQUEST, forecast_url),
            self.air_quality_request(aqi_url),
        ];
        // Only Automatic mode needs this: Manual already has the exact typed name, and IP
        // mode's own geolocation response already carries a city field (see
        // `parse_ip_location`), so a second network round-trip would be redundant there.
        if self.settings.location_mode == LocationMode::Automatic {
            let lookup_url = format!(
                "https://api.bigdatacloud.net/data/reverse-geocode-client?latitude={:.4}&longitude={:.4}&localityLanguage=en",
                latitude, longitude
            );
            effects.push(self.location_lookup_request(lookup_url));
        }
        effects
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
        if self.active_location_lookup_request.as_deref() == Some(request_id) {
            return self.handle_location_lookup_response(status, body, transport_error);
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
                Ok((location, city)) => {
                    self.location = Some(location);
                    self.location_city = city;
                    self.request_forecast()
                }
                Err(_error) => self.refresh_manual_or_fallback(),
            },
            RequestKind::Forecast => match parse_forecast(body, self.settings.temperature_unit) {
                Ok(parsed) => {
                    self.snapshot = Some(parsed.snapshot);
                    self.hourly = parsed.hourly;
                    self.daily = parsed.daily;
                    self.timezone = parsed.timezone;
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

    /// Reverse geocoding is fetched from a separate host/request than the main forecast,
    /// entirely independent of `self.error`/`self.loading` -- if it fails, `location_label`
    /// just falls back to the coarser timezone-derived guess instead of the header going
    /// blank or the whole card failing.
    fn handle_location_lookup_response(
        &mut self,
        status: Option<u16>,
        body: &str,
        transport_error: Option<String>,
    ) -> Vec<Value> {
        self.active_location_lookup_request = None;
        if transport_error.is_some() || !status.is_some_and(|status| (200..300).contains(&status)) {
            return Vec::new();
        }
        match parse_reverse_geocode(body) {
            Some(city) => {
                self.location_city = Some(city);
                vec![invalidate_bar()]
            }
            None => Vec::new(),
        }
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

    fn location_lookup_request(&mut self, url: String) -> Value {
        self.request_serial = self.request_serial.wrapping_add(1);
        let request_id = format!("{LOCATION_LOOKUP_REQUEST}-{}", self.request_serial);
        self.active_location_lookup_request = Some(request_id.clone());
        http_request(&request_id, url)
    }

    fn fail(&mut self, error: String) -> Vec<Value> {
        self.error = Some(error);
        vec![invalidate_bar()]
    }

    /// While the weather-menu card is open, the pill recolors itself as a matched
    /// icon+background pair (`secondary_container`/`on_secondary_container`) -- the same
    /// "selected" treatment a native bar widget like battery gives itself, now reachable
    /// because the extension palette covers the full Material role set rather than a
    /// restricted subset with no safe `on_secondary` to pair with a `secondary` fill.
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
        let (fg, fg_muted) = if self.is_menu_open {
            ("on_secondary_container", "on_secondary_container")
        } else {
            ("on_surface", "on_surface_variant")
        };
        let mut children = vec![if self.loading {
            json!({ "kind": "loading_indicator", "size": 24.0, "style": { "color": fg_muted } })
        } else {
            icon_node(icon, 16.0, fg_muted)
        }];
        if !temperature.is_empty() {
            children.push(text_node(&temperature, 13.0, true, fg));
        }
        if self.settings.show_condition && !condition.is_empty() {
            children.push(text_node(condition, 12.0, false, fg_muted));
        }
        let style = if self.is_menu_open {
            json!({ "padding": 4.0, "corner_radius": 999.0, "background": "secondary_container" })
        } else {
            Value::Null
        };
        json!({
            "root": {
                "kind": "container",
                "direction": "row",
                "children": children,
                "style": style,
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
            let mut children = vec![self.card_location_header(), self.card_hero(snapshot)];
            if !self.hourly.is_empty() {
                children.push(section_label("HOURLY FORECAST"));
                children.push(self.card_hourly_strip());
            }
            if !self.daily.is_empty() {
                children.push(section_label(&format!("{DAILY_DAYS}-DAY FORECAST")));
                children.push(self.card_daily_list());
            }
            children.push(json!({
                "kind": "container",
                "direction": "column",
                "gap": 3.0,
                "children": [self.card_humidity_and_wind(snapshot), self.card_air_quality()]
            }));
            json!({
                "kind": "container",
                "direction": "column",
                "children": children,
                "gap": 14.0,
                "align_items": "stretch",
                "style": { "width": 336.0 }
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
            "style": { "width": 300.0, "padding": 32.0 },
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
            "style": { "width": 300.0, "padding": 32.0 },
            "children": children
        })
    }

    /// Manual mode already carries the exact name the user typed. Automatic/IP modes only
    /// resolve coordinates, so `location_city` (reverse-geocoded, or read straight off the
    /// IP provider's response) is preferred when available, falling back to the city segment
    /// of the IANA timezone the forecast response carries (e.g. "Asia/Kolkata" -> "Kolkata")
    /// -- a coarser but always-available last resort if the lookup itself failed.
    fn location_label(&self) -> Option<String> {
        if self.settings.location_mode == LocationMode::Manual && !self.settings.location.is_empty() {
            return Some(self.settings.location.clone());
        }
        self.location_city
            .clone()
            .or_else(|| self.timezone.as_deref().map(location_label_from_timezone))
    }

    fn last_updated_label(&self) -> String {
        if self.minutes_since_refresh == 0 {
            "UPDATED JUST NOW".to_owned()
        } else {
            format!("UPDATED {} MIN AGO", self.minutes_since_refresh)
        }
    }

    /// Kept as a separate top-level card section (rather than nested inside `card_hero`) so
    /// it stretches to the card's full width exactly like every other section -- an extra
    /// wrapping level here previously left this row and `card_hero`'s row without a definite
    /// width to run `space_between` against, collapsing them down to their shrink-wrapped
    /// content size and wrapping text character-by-character.
    fn card_location_header(&self) -> Value {
        let location = self.location_label();
        let mut title_row = vec![text_node(
            location.as_deref().unwrap_or("Weather"),
            20.0,
            true,
            "on_surface",
        )];
        if location.is_some() {
            title_row.push(icon_node("location_on", 16.0, "primary"));
        }
        json!({
            "kind": "container",
            "direction": "row",
            "align_items": "center",
            "justify_content": "space_between",
            "children": [
                {
                    "kind": "container",
                    "direction": "column",
                    "gap": 2.0,
                    "children": [
                        {
                            "kind": "container",
                            "direction": "row",
                            "align_items": "center",
                            "gap": 6.0,
                            "children": title_row
                        },
                        text_node(&self.last_updated_label(), 10.0, true, "primary")
                    ]
                },
                {
                    "kind": "icon_button",
                    "icon_name": "refresh",
                    "event_id": "refresh",
                    "style": {
                        "color": "on_surface_variant",
                        "padding": 8.0,
                        "corner_radius": 999.0,
                        "background": "surface_container"
                    }
                }
            ]
        })
    }

    fn card_hero(&self, snapshot: &WeatherSnapshot) -> Value {
        let icon = weather_icon(snapshot.weather_code, snapshot.is_day);
        let condition = weather_description(snapshot.weather_code);
        let (today_high, today_low) = self
            .daily
            .first()
            .map(|day| (Some(day.high), Some(day.low)))
            .unwrap_or((None, None));

        let temp_str = format!("{:.0}", snapshot.temperature);
        let temp_row = json!({
            "kind": "container",
            "direction": "row",
            "align_items": "start",
            "children": [
                text_node(&temp_str, 60.0, false, "on_surface"),
                text_node(&snapshot.unit, 30.0, false, "primary")
            ]
        });

        let mut hero_left = vec![
            temp_row,
            text_node(condition, 18.0, false, "on_surface_variant"),
        ];

        if let (Some(high), Some(low)) = (today_high, today_low) {
            hero_left.push(json!({
                "kind": "container",
                "direction": "row",
                "align_items": "center",
                "gap": 6.0,
                "style": {
                    "padding": 8.0,
                    "corner_radius": 10.0,
                    "background": "surface_container"
                },
                "children": [
                    text_node(&format_degrees(high), 13.0, true, "on_surface"),
                    text_node("·", 13.0, false, "on_surface_variant"),
                    text_node(&format_degrees(low), 13.0, false, "on_surface_variant")
                ]
            }));
        }

        json!({
            "kind": "container",
            "direction": "row",
            "align_items": "center",
            "justify_content": "space_between",
            "gap": 12.0,
            "children": [
                {
                    "kind": "container",
                    "direction": "column",
                    "gap": 6.0,
                    "style": { "flex_grow": 1.0 },
                    "children": hero_left
                },
                {
                    "kind": "container",
                    "direction": "stack",
                    "style": { "width": 112.0, "height": 112.0 },
                    "children": [
                        {
                            "kind": "container",
                            "direction": "row",
                            "style": {
                                "width": 112.0,
                                "height": 112.0,
                                "corner_radius": 56.0,
                                "background": "primary_container",
                                "opacity": 0.35
                            }
                        },
                        {
                            "kind": "container",
                            "direction": "row",
                            "align_items": "center",
                            "justify_content": "center",
                            "style": { "width": 112.0, "height": 112.0 },
                            "children": [{
                                "kind": "container",
                                "direction": "row",
                                "align_items": "center",
                                "justify_content": "center",
                                "style": {
                                    "width": 84.0,
                                    "height": 84.0,
                                    "corner_radius": 42.0,
                                    "background": "surface_container"
                                },
                                "children": [icon_node(icon, 40.0, "primary")]
                            }]
                        }
                    ]
                }
            ]
        })
    }

    fn card_hourly_strip(&self) -> Value {
        let tiles: Vec<Value> = self
            .hourly
            .iter()
            .map(|hour| {
                let is_now = hour.label == "Now";
                let (label_fg, icon_fg, temp_fg, tile_bg) = if is_now {
                    ("on_primary_container", "on_primary_container", "on_primary_container", "primary_container")
                } else {
                    ("on_surface_variant", "on_surface_variant", "on_surface", "surface_container")
                };
                let mut children = vec![text_node(&hour.label, 11.0, is_now, label_fg)];
                children.push(icon_node(weather_icon(hour.weather_code, true), 22.0, icon_fg));
                children.push(text_node(&format_degrees(hour.temperature), 14.0, true, temp_fg));
                if let Some(chance) = hour.precipitation_probability
                    && chance > 0.0
                {
                    let chance_fg = if is_now { "on_primary_container" } else { "on_surface_variant" };
                    children.push(json!({
                        "kind": "container",
                        "direction": "row",
                        "align_items": "center",
                        "gap": 2.0,
                        "children": [
                            icon_node("water_drop", 10.0, chance_fg),
                            text_node(&format!("{chance:.0}%"), 10.0, false, chance_fg)
                        ]
                    }));
                }
                let mut card_style = json!({
                    "width": 58.0,
                    "padding": 10.0,
                    "corner_radius": 10.0,
                    "background": tile_bg
                });
                if is_now {
                    card_style["border_width"] = json!(1.0);
                    card_style["border_color"] = json!("primary");
                }
                json!({
                    "kind": "container",
                    "direction": "column",
                    "align_items": "center",
                    "gap": 6.0,
                    "style": card_style,
                    "children": children
                })
            })
            .collect();
        json!({
            "kind": "container",
            "direction": "row",
            "gap": 3.0,
            "style": { "width": 336.0, "overflow": "scroll" },
            "children": tiles
        })
    }

    /// Only "Today" gets a filled tonal background, like the selected segment in a Material
    /// You grouped-button row -- every other day sits flat against the card so the highlight
    /// reads as a single call-out rather than a stack of identical boxed rows.
    fn card_daily_list(&self) -> Value {
        let rows: Vec<Value> = self
            .daily
            .iter()
            .map(|day| {
                let (label_fg, icon_fg, desc_fg, low_fg, high_fg) = if day.is_today {
                    (
                        "on_primary_container",
                        "on_primary_container",
                        "on_primary_container",
                        "on_primary_container",
                        "on_primary_container",
                    )
                } else {
                    (
                        "on_surface",
                        "on_surface_variant",
                        "on_surface_variant",
                        "on_surface_variant",
                        "on_surface",
                    )
                };

                let mut row_style = json!({ "padding": 12.0, "corner_radius": 16.0 });
                if day.is_today {
                    row_style["background"] = json!("primary_container");
                    row_style["border_width"] = json!(1.0);
                    row_style["border_color"] = json!("primary");
                }

                json!({
                    "kind": "container",
                    "direction": "row",
                    "align_items": "center",
                    "gap": 10.0,
                    "style": row_style,
                    "children": [
                        {
                            "kind": "container",
                            "direction": "row",
                            "style": { "width": 44.0 },
                            "children": [text_node(&day.label, 13.0, true, label_fg)]
                        },
                        icon_node(weather_icon(day.weather_code, true), 18.0, icon_fg),
                        {
                            "kind": "container",
                            "direction": "row",
                            "style": { "flex_grow": 1.0 },
                            "children": [text_node(weather_description(day.weather_code), 13.0, false, desc_fg)]
                        },
                        {
                            "kind": "container",
                            "direction": "row",
                            "align_items": "center",
                            "gap": 12.0,
                            "children": [
                                text_node(&format_degrees(day.low), 13.0, false, low_fg),
                                text_node(&format_degrees(day.high), 13.0, true, high_fg)
                            ]
                        }
                    ]
                })
            })
            .collect();

        json!({
            "kind": "container",
            "direction": "column",
            "gap": 4.0,
            "children": rows
        })
    }

    fn card_humidity_and_wind(&self, snapshot: &WeatherSnapshot) -> Value {
        let humidity_val = snapshot
            .humidity
            .map(|h| format!("{h:.0}%"))
            .unwrap_or_else(|| "--%".into());

        let wind_val = snapshot
            .wind_speed
            .map(|w| format!("{w:.0}"))
            .unwrap_or_else(|| "--".into());

        json!({
            "kind": "container",
            "direction": "row",
            "gap": 3.0,
            "children": [
                {
                    "kind": "container",
                    "direction": "column",
                    "gap": 6.0,
                    "style": {
                        "flex_grow": 1.0,
                        "padding": 14.0,
                        "corner_radius": 18.0,
                        "background": "primary_container"
                    },
                    "children": [
                        {
                            "kind": "container",
                            "direction": "row",
                            "align_items": "center",
                            "gap": 4.0,
                            "children": [
                                icon_node("water_drop", 14.0, "on_primary_container"),
                                text_node("HUMIDITY", 11.0, true, "on_primary_container")
                            ]
                        },
                        text_node(&humidity_val, 26.0, true, "on_primary_container")
                    ]
                },
                {
                    "kind": "container",
                    "direction": "column",
                    "gap": 6.0,
                    "style": {
                        "flex_grow": 1.0,
                        "padding": 14.0,
                        "corner_radius": 18.0,
                        "background": "surface_container"
                    },
                    "children": [
                        {
                            "kind": "container",
                            "direction": "row",
                            "align_items": "center",
                            "gap": 4.0,
                            "children": [
                                icon_node("air", 14.0, "on_surface_variant"),
                                text_node("WIND", 11.0, true, "on_surface_variant")
                            ]
                        },
                        {
                            "kind": "container",
                            "direction": "row",
                            "align_items": "baseline",
                            "gap": 4.0,
                            "children": [
                                text_node(&wind_val, 26.0, true, "on_surface"),
                                text_node("km/h", 13.0, false, "on_surface_variant")
                            ]
                        }
                    ]
                }
            ]
        })
    }

    /// Always returns a section (never `None`) so the card's height doesn't jump once the
    /// air-quality request -- independent of, and typically a little slower than, the main
    /// forecast fetch -- actually resolves. A card that grows out from under itself moments
    /// after opening reads as broken, not "progressively loading".
    fn card_air_quality(&self) -> Value {
        let (status, badge_color, active_segments, is_error) = if let Some(info) = &self.air_quality {
            let segs = match info.us_aqi {
                0..=50 => 1,
                51..=100 => 2,
                101..=150 => 3,
                151..=200 => 4,
                _ => 5,
            };
            if info.is_unhealthy() {
                (
                    format!("{} · {}", info.us_aqi, info.category()),
                    "error",
                    segs,
                    true,
                )
            } else {
                (
                    format!("{} · {}", info.us_aqi, info.category()),
                    "primary",
                    segs,
                    false,
                )
            }
        } else if self.air_quality_error.is_some() {
            ("Unavailable".to_owned(), "on_surface_variant", 0, false)
        } else {
            ("Checking…".to_owned(), "on_surface_variant", 0, false)
        };

        let (badge_bg, badge_fg) = if is_error {
            ("error_container", "on_error_container")
        } else if active_segments > 0 {
            ("primary_container", "on_primary_container")
        } else {
            ("surface_container_high", "on_surface_variant")
        };

        let total_segments = 5;
        let mut segments = Vec::with_capacity(total_segments);
        for i in 0..total_segments {
            let is_active = i < active_segments;
            let bg = if is_active {
                badge_color
            } else {
                "surface_container_highest"
            };
            segments.push(json!({
                "kind": "container",
                "style": {
                    "flex_grow": 1.0,
                    "height": 4.0,
                    "corner_radius": 2.0,
                    "background": bg
                }
            }));
        }

        json!({
            "kind": "container",
            "direction": "column",
            "gap": 14.0,
            "style": {
                "padding": 14.0,
                "corner_radius": 18.0,
                "background": "surface_container"
            },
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
                            "gap": 8.0,
                            "children": [
                                {
                                    "kind": "container",
                                    "direction": "row",
                                    "align_items": "center",
                                    "justify_content": "center",
                                    "style": {
                                        "width": 30.0,
                                        "height": 30.0,
                                        "corner_radius": 15.0,
                                        "background": badge_bg
                                    },
                                    "children": [icon_node("temp_preferences_eco", 15.0, badge_fg)]
                                },
                                text_node("Air Quality", 13.0, true, "on_surface")
                            ]
                        },
                        {
                            "kind": "container",
                            "style": {
                                "padding": 6.0,
                                "corner_radius": 8.0,
                                "background": badge_bg
                            },
                            "children": [text_node(&status, 12.0, true, badge_fg)]
                        }
                    ]
                },
                {
                    "kind": "container",
                    "direction": "row",
                    "gap": 4.0,
                    "align_items": "center",
                    "children": segments
                }
            ]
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
    #[serde(default)]
    timezone: Option<String>,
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
    #[serde(default)]
    city: String,
}

fn parse_ip_location(body: &str) -> Result<(Location, Option<String>), String> {
    let response: IpLocationResponse = serde_json::from_str(body)
        .map_err(|error| format!("invalid ip location response: {error}"))?;
    if !response.success {
        return Err(response
            .message
            .unwrap_or_else(|| "IP geolocation failed".into()));
    }
    let city = (!response.city.trim().is_empty()).then_some(response.city);
    Ok((
        Location {
            latitude: response.latitude,
            longitude: response.longitude,
        },
        city,
    ))
}

#[derive(Deserialize, Default)]
struct ReverseGeocodeResponse {
    #[serde(default)]
    city: String,
    #[serde(default)]
    locality: String,
    #[serde(default, rename = "principalSubdivision")]
    principal_subdivision: String,
}

/// BigDataCloud's free, keyless reverse-geocode endpoint -- the same "nearest named place
/// for these coordinates" job wttr.in does internally for its `nearest_area` field, just
/// called out explicitly since Open-Meteo (used for the actual forecast) has no reverse
/// lookup of its own. `city` is usually populated; sparsely-populated areas fall back to
/// `locality`, then the subdivision (state/province) name.
fn parse_reverse_geocode(body: &str) -> Option<String> {
    let response: ReverseGeocodeResponse = serde_json::from_str(body).ok()?;
    [response.city, response.locality, response.principal_subdivision]
        .into_iter()
        .find(|value| !value.trim().is_empty())
}

struct ParsedForecast {
    snapshot: WeatherSnapshot,
    hourly: Vec<HourlyEntry>,
    daily: Vec<DailyEntry>,
    timezone: Option<String>,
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
        timezone: response.timezone,
    })
}

/// Derives a human-readable location label from an IANA timezone name (e.g.
/// `"Asia/Kolkata"` -> `"Kolkata"`, `"America/New_York"` -> `"New York"`). Automatic and
/// IP-based location modes never resolve a city name of their own -- only coordinates -- so
/// this is the only free, always-available way to label "where this forecast is for" without
/// adding a whole separate reverse-geocoding request.
fn location_label_from_timezone(timezone: &str) -> String {
    timezone
        .rsplit('/')
        .next()
        .unwrap_or(timezone)
        .replace('_', " ")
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
        51..=67 | 80..=84 => "rainy",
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

/// Bare degree number with no C/F suffix, for the hero and daily rows where the unit is
/// already implied by context and the extra letter is just visual noise.
fn format_degrees(value: f64) -> String {
    format!("{value:.0}°")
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
            use view::SemanticColorToken as T;
            match name.replace('-', "_").as_str() {
                "surface" => Some(T::Surface),
                "on_surface" => Some(T::OnSurface),
                "surface_dim" => Some(T::SurfaceDim),
                "surface_bright" => Some(T::SurfaceBright),
                "surface_container_lowest" => Some(T::SurfaceContainerLowest),
                "surface_container_low" => Some(T::SurfaceContainerLow),
                "surface_container" => Some(T::SurfaceContainer),
                "surface_container_high" => Some(T::SurfaceContainerHigh),
                "surface_container_highest" => Some(T::SurfaceContainerHighest),
                "surface_variant" => Some(T::SurfaceVariant),
                "on_surface_variant" => Some(T::OnSurfaceVariant),
                "inverse_surface" => Some(T::InverseSurface),
                "inverse_on_surface" => Some(T::InverseOnSurface),
                "outline" => Some(T::Outline),
                "outline_variant" => Some(T::OutlineVariant),
                "shadow" => Some(T::Shadow),
                "scrim" => Some(T::Scrim),
                "surface_tint" => Some(T::SurfaceTint),
                "primary" => Some(T::Primary),
                "on_primary" => Some(T::OnPrimary),
                "primary_container" => Some(T::PrimaryContainer),
                "on_primary_container" => Some(T::OnPrimaryContainer),
                "inverse_primary" => Some(T::InversePrimary),
                "primary_fixed" => Some(T::PrimaryFixed),
                "primary_fixed_dim" => Some(T::PrimaryFixedDim),
                "on_primary_fixed" => Some(T::OnPrimaryFixed),
                "on_primary_fixed_variant" => Some(T::OnPrimaryFixedVariant),
                "secondary" => Some(T::Secondary),
                "on_secondary" => Some(T::OnSecondary),
                "secondary_container" => Some(T::SecondaryContainer),
                "on_secondary_container" => Some(T::OnSecondaryContainer),
                "secondary_fixed" => Some(T::SecondaryFixed),
                "secondary_fixed_dim" => Some(T::SecondaryFixedDim),
                "on_secondary_fixed" => Some(T::OnSecondaryFixed),
                "on_secondary_fixed_variant" => Some(T::OnSecondaryFixedVariant),
                "tertiary" => Some(T::Tertiary),
                "on_tertiary" => Some(T::OnTertiary),
                "tertiary_container" => Some(T::TertiaryContainer),
                "on_tertiary_container" => Some(T::OnTertiaryContainer),
                "tertiary_fixed" => Some(T::TertiaryFixed),
                "tertiary_fixed_dim" => Some(T::TertiaryFixedDim),
                "on_tertiary_fixed" => Some(T::OnTertiaryFixed),
                "on_tertiary_fixed_variant" => Some(T::OnTertiaryFixedVariant),
                "error" => Some(T::Error),
                "on_error" => Some(T::OnError),
                "error_container" => Some(T::ErrorContainer),
                "on_error_container" => Some(T::OnErrorContainer),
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
            border_width: as_f32("border_width"),
            border_color: value
                .get("border_color")
                .and_then(Value::as_str)
                .and_then(color_token),
            min_width: as_f32("min_width"),
            max_width: as_f32("max_width"),
            min_height: as_f32("min_height"),
            max_height: as_f32("max_height"),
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
    fn automatic_mode_reverse_geocodes_coordinates_to_a_city_name() {
        let mut state = WeatherState::default();
        state.handle_event(Event::ContributionSettingsChanged {
            contribution_id: "bar".into(),
            settings: json!({ "location_mode": "automatic" }),
        });
        let effects = state.handle_event(Event::LocationResponse {
            latitude: Some(22.5726),
            longitude: Some(88.3639),
            accuracy_meters: Some(500.0),
            error: None,
        });
        let lookup_request = effects[2]["request_id"].as_str().unwrap().to_owned();
        assert!(lookup_request.starts_with(LOCATION_LOOKUP_REQUEST));
        assert!(effects[2]["url"].as_str().unwrap().contains("bigdatacloud"));

        state.handle_event(Event::HttpResponse {
            request_id: lookup_request,
            status: Some(200),
            body: json!({ "city": "Kolkata", "locality": "", "principalSubdivision": "West Bengal" })
                .to_string(),
            error: None,
        });
        assert_eq!(state.location_label().as_deref(), Some("Kolkata"));
    }

    #[test]
    fn reverse_geocode_failure_falls_back_to_timezone_derived_label() {
        let mut state = WeatherState::default();
        state.handle_event(Event::ContributionSettingsChanged {
            contribution_id: "bar".into(),
            settings: json!({ "location_mode": "automatic" }),
        });
        let effects = state.handle_event(Event::LocationResponse {
            latitude: Some(22.5726),
            longitude: Some(88.3639),
            accuracy_meters: Some(500.0),
            error: None,
        });
        let forecast_request = effects[0]["request_id"].as_str().unwrap().to_owned();
        let lookup_request = effects[2]["request_id"].as_str().unwrap().to_owned();

        state.handle_event(Event::HttpResponse {
            request_id: lookup_request,
            status: Some(503),
            body: String::new(),
            error: None,
        });
        assert!(state.location_city.is_none());

        let mut body: serde_json::Value =
            serde_json::from_str(&forecast_body_with_hourly_and_daily()).unwrap();
        body["timezone"] = json!("Asia/Kolkata");
        state.handle_event(Event::HttpResponse {
            request_id: forecast_request,
            status: Some(200),
            body: body.to_string(),
            error: None,
        });
        assert_eq!(state.location_label().as_deref(), Some("Kolkata"));
        assert!(state.snapshot.is_some(), "a failed reverse geocode must not block the forecast");
    }

    #[test]
    fn ip_mode_captures_city_directly_from_the_geolocation_response() {
        let mut state = WeatherState::default();
        let effects = state.handle_event(Event::ContributionSettingsChanged {
            contribution_id: "bar".into(),
            settings: json!({ "location_mode": "ip" }),
        });
        let ip_request = effects[0]["request_id"].as_str().unwrap().to_owned();
        let effects = state.handle_event(Event::HttpResponse {
            request_id: ip_request,
            status: Some(200),
            body: json!({
                "success": true,
                "latitude": 22.5726,
                "longitude": 88.3639,
                "city": "Kolkata"
            })
            .to_string(),
            error: None,
        });
        // IP mode already has a city from this one response -- no separate reverse-geocode
        // request should follow (unlike Automatic mode).
        assert_eq!(effects.len(), 2);
        assert_eq!(state.location_label().as_deref(), Some("Kolkata"));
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
        assert_eq!(weather_icon(53, true), "rainy");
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
        assert!(card.contains("29"));
        assert!(card.contains("HOURLY FORECAST"));
        assert!(card.contains(&format!("{DAILY_DAYS}-DAY FORECAST")));
        assert!(card.contains("HUMIDITY"));
        assert!(card.contains("WIND"));
        assert!(card.contains("Air Quality"));
        assert!(card.contains("Unhealthy"));
        assert!(card.contains("UPDATED JUST NOW"));
    }

    #[test]
    fn card_hero_shows_manual_location_name_verbatim() {
        let mut state = WeatherState::default();
        let effects = state.handle_event(Event::ContributionSettingsChanged {
            contribution_id: "bar".into(),
            settings: json!({
                "location_mode": "manual",
                "location": "Paris",
                "latitude": 48.8566,
                "longitude": 2.3522
            }),
        });
        let forecast_request = effects[0]["request_id"].as_str().unwrap().to_owned();
        state.handle_event(Event::HttpResponse {
            request_id: forecast_request,
            status: Some(200),
            body: forecast_body_with_hourly_and_daily(),
            error: None,
        });
        let card = state.card_view().to_string();
        assert!(card.contains("Paris"));
    }

    #[test]
    fn card_hero_falls_back_to_timezone_derived_location_when_not_manual() {
        let mut state = WeatherState::default();
        let effects = state.handle_event(Event::ContributionSettingsChanged {
            contribution_id: "bar".into(),
            settings: json!({ "location_mode": "manual", "latitude": 22.5726, "longitude": 88.3639 }),
        });
        let forecast_request = effects[0]["request_id"].as_str().unwrap().to_owned();
        let mut body: serde_json::Value =
            serde_json::from_str(&forecast_body_with_hourly_and_daily()).unwrap();
        body["timezone"] = json!("Asia/Kolkata");
        state.handle_event(Event::HttpResponse {
            request_id: forecast_request,
            status: Some(200),
            body: body.to_string(),
            error: None,
        });
        assert_eq!(state.location_label().as_deref(), Some("Kolkata"));
        let card = state.card_view().to_string();
        assert!(card.contains("Kolkata"));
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
    }

    #[test]
    fn pill_recolors_as_a_matched_pair_while_the_menu_is_open() {
        let mut state = state_with_forecast_loaded();

        let closed = state.pill_view().to_string();
        assert!(closed.contains("on_surface"));
        assert!(!closed.contains("secondary_container"));

        state.handle_event(Event::BarMenuOpened {
            contribution_id: "weather-menu".into(),
        });
        let open = state.pill_view().to_string();
        assert!(open.contains("on_secondary_container"));
        assert!(open.contains("\"background\":\"secondary_container\""));

        state.handle_event(Event::BarMenuClosed {
            contribution_id: "weather-menu".into(),
        });
        let closed_again = state.pill_view().to_string();
        assert!(!closed_again.contains("secondary_container"));
    }
}
