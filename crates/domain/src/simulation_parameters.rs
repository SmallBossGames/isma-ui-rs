//! Simulation parameter files: the `*.params.json` format (Kotlin
//! `SimulationParametersModel` and its sub-models).

use serde::{Deserialize, Serialize};

/// Cauchy initial values (start/end/step).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CauchyInitials {
    pub start_time: f64,
    pub end_time: f64,
    pub initial_step: f64,
}

/// Event detection parameters.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EventDetectionParameters {
    pub is_event_detection_in_use: bool,
    pub gamma: f64,
    pub low_border: f64,
}

/// Integration method parameters.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IntegrationMethodParameters {
    pub selected_method: String,
    pub accuracy: f64,
    pub is_accuracy_in_use: bool,
    pub is_stable_in_use: bool,
}

/// The reference's startup values: 0..10 with step 0.1, no method chosen
/// until the runner lists them, accuracy 0.1, gamma 0.8, low border 0.001.
impl Default for SimulationParameters {
    fn default() -> Self {
        Self {
            cauchy_initials: CauchyInitials {
                start_time: 0.0,
                end_time: 10.0,
                initial_step: 0.1,
            },
            event_detection_parameters: EventDetectionParameters {
                is_event_detection_in_use: false,
                gamma: 0.8,
                low_border: 0.001,
            },
            integration_method_parameters: IntegrationMethodParameters {
                selected_method: String::new(),
                accuracy: 0.1,
                is_accuracy_in_use: false,
                is_stable_in_use: false,
            },
        }
    }
}

/// The `*.params.json` document. Unknown keys are ignored on load (parity
/// with the reference's `ignoreUnknownKeys`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SimulationParameters {
    pub cauchy_initials: CauchyInitials,
    pub event_detection_parameters: EventDetectionParameters,
    pub integration_method_parameters: IntegrationMethodParameters,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_and_unknown_keys() {
        let parameters = SimulationParameters {
            cauchy_initials: CauchyInitials {
                start_time: 0.0,
                end_time: 10.0,
                initial_step: 0.1,
            },
            event_detection_parameters: EventDetectionParameters {
                is_event_detection_in_use: true,
                gamma: 0.8,
                low_border: 0.001,
            },
            integration_method_parameters: IntegrationMethodParameters {
                selected_method: "radau5".to_string(),
                accuracy: 0.1,
                is_accuracy_in_use: false,
                is_stable_in_use: true,
            },
        };

        let serialized = serde_json::to_string(&parameters).unwrap();
        assert!(serialized.contains("\"selectedMethod\":\"radau5\""));
        assert!(serialized.contains("\"isEventDetectionInUse\":true"));

        // Older files may carry removed fields; they still load.
        let mut document: serde_json::Value = serde_json::from_str(&serialized).unwrap();
        document["removedInFutureVersion"] = serde_json::json!(42);
        let deserialized: SimulationParameters = serde_json::from_value(document).unwrap();
        assert_eq!(deserialized, parameters);
    }
}
