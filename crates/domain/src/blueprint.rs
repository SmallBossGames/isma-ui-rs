//! The blueprint (statechart) model: states, transactions and loop
//! transactions; the `*.iscm2` JSON format (Kotlin `BlueprintModelSerializer`)
//! and the LISMA codegen (Kotlin `LismaCodegen`). The Kotlin reference calls
//! these transitions `transactions`; the app's UI copy and code say
//! "transition" for the same concept.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};

use crate::lisma_text::{CodeRegion, LismaTextModel};

/// Name of the fixed main state.
pub const MAIN_STATE: &str = "Main";
/// Name of the fixed init state.
pub const INIT_STATE: &str = "init";
/// The LISMA predicate standing for "always true" (Kotlin `LISMA_TRUE`).
const LISMA_TRUE: &str = "1 > 0";

/// A state box on the blueprint canvas.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BlueprintState {
    pub canvas_position_x: f64,
    pub canvas_position_y: f64,
    pub name: String,
    /// The state's LISMA body text.
    pub text: String,
}

/// A transition between two states.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BlueprintTransaction {
    pub start_state_name: String,
    pub end_state_name: String,
    pub predicate: String,
    #[serde(default)]
    pub alias: String,
}

/// A self-transition (loop) on one state, carrying its own LISMA text.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BlueprintLoopTransaction {
    pub state_name: String,
    pub predicate: String,
    #[serde(default)]
    pub alias: String,
    pub text: String,
}

/// The blueprint model (Kotlin `BlueprintModel`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BlueprintModel {
    pub main: BlueprintState,
    pub init: BlueprintState,
    pub states: Vec<BlueprintState>,
    pub transactions: Vec<BlueprintTransaction>,
    pub loop_transactions: Vec<BlueprintLoopTransaction>,
}

impl BlueprintModel {
    /// The empty blueprint (Kotlin `BlueprintModel.empty`): fixed Main and
    /// init states at their reference positions.
    pub fn empty() -> Self {
        Self {
            main: BlueprintState {
                canvas_position_x: 10.0,
                canvas_position_y: 10.0,
                name: MAIN_STATE.to_string(),
                text: String::new(),
            },
            init: BlueprintState {
                canvas_position_x: 10.0,
                canvas_position_y: 100.0,
                name: INIT_STATE.to_string(),
                text: String::new(),
            },
            states: Vec::new(),
            transactions: Vec::new(),
            loop_transactions: Vec::new(),
        }
    }

    /// Parses the `*.iscm2` JSON format. Unknown keys are ignored (parity
    /// with the reference's `ignoreUnknownKeys`).
    pub fn from_json(json: &str) -> Result<Self, serde_json::Error> {
        serde_json::from_str(json)
    }

    /// Serializes to the `*.iscm2` JSON format (compact, as the reference's
    /// kotlinx `Json` default).
    pub fn to_json(&self) -> String {
        serde_json::to_string(self).expect("blueprint model is serializable")
    }
}

/// Generates the LISMA text for a blueprint (Kotlin `BlueprintModel.toLismaText`).
///
/// Transaction blocks are grouped by `"<endState> (<predicate>)"` in
/// first-transaction order; loop transactions become a `<state>_pseudo_1`
/// state followed by the real state guarded by `1 > 0`. The code regions
/// back the error list's fragment column.
pub fn to_lisma_text(model: &BlueprintModel) -> LismaTextModel {
    let mut regions: Vec<CodeRegion> = Vec::new();
    let mut text = String::new();

    // States by name; later duplicates win (Kotlin `associateBy`).
    let states: HashMap<&str, &str> = model
        .states
        .iter()
        .map(|state| (state.name.as_str(), state.text.as_str()))
        .collect();

    text.push_str(&model.main.text);
    text.push('\n');

    // Group transactions into state blocks, preserving first-seen order
    // (Kotlin `LinkedHashMap`).
    struct StateBlock<'a> {
        state_name: &'a str,
        transaction_key: String,
        text: &'a str,
        input_states: Vec<&'a str>,
    }

    impl StateBlock<'_> {
        fn render(&self) -> String {
            let mut block = String::new();
            block.push_str(&format!("state {} {{\n", self.transaction_key));
            block.push_str(self.text);
            block.push('\n');
            block.push_str("} from ");
            if self.input_states.is_empty() {
                // Kotlin deletes the trailing " from " and appends ';',
                // leaving the space between '}' and ';'.
                block.truncate(block.len() - "from ".len());
                block.push(';');
            } else {
                for input in &self.input_states {
                    block.push_str(input);
                    block.push(',');
                }
                let last = block.len() - 1;
                block.replace_range(last.., ";");
            }
            block
        }
    }

    let mut blocks: Vec<StateBlock> = Vec::new();
    for transaction in &model.transactions {
        let key = create_transaction_key(&transaction.end_state_name, &transaction.predicate);
        match blocks.iter().position(|block| block.transaction_key == key) {
            Some(ix) => blocks[ix].input_states.push(&transaction.start_state_name),
            None => {
                let target_text = states
                    .get(transaction.end_state_name.as_str())
                    .copied()
                    .unwrap_or("");
                blocks.push(StateBlock {
                    state_name: &transaction.end_state_name,
                    transaction_key: key,
                    text: target_text,
                    input_states: vec![&transaction.start_state_name],
                });
            }
        }
    }

    for block in &blocks {
        append_fragment(
            &mut text,
            &mut regions,
            block.state_name,
            &block.render(),
            1,
        );
    }

    for loop_transaction in &model.loop_transactions {
        let fragment = loop_to_lisma(loop_transaction, &states);
        append_fragment(
            &mut text,
            &mut regions,
            &loop_transaction.state_name,
            &fragment,
            2,
        );
    }

    LismaTextModel {
        full_text: text,
        regions,
    }
}

fn append_fragment(
    text: &mut String,
    regions: &mut Vec<CodeRegion>,
    name: &str,
    fragment_text: &str,
    extra_blank_lines: usize,
) {
    let start_line = text.matches('\n').count() as i32 + 1;
    text.push_str(fragment_text);
    text.push('\n');
    for _ in 0..extra_blank_lines {
        text.push('\n');
    }
    let mut fragment_lines = fragment_text.split('\n').count() as i32;
    if fragment_text.ends_with('\n') {
        fragment_lines -= 1;
    }
    regions.push(CodeRegion {
        name: name.to_string(),
        start_line,
        end_line: start_line + fragment_lines - 1,
    });
}

/// The LISMA fragment for one loop transaction: a pseudo state carrying the
/// loop text, then the real state guarded by `1 > 0` (Kotlin
/// `BlueprintLoopTransactionModel.toLisma`).
fn loop_to_lisma(
    loop_transaction: &BlueprintLoopTransaction,
    states: &HashMap<&str, &str>,
) -> String {
    let pseudo_state_name = format!("{}_pseudo_1", loop_transaction.state_name);
    let state_text = states
        .get(loop_transaction.state_name.as_str())
        .copied()
        .unwrap_or("");

    let mut fragment = String::new();
    fragment.push_str(&format!(
        "state {pseudo_state_name} ({}) {{\n",
        loop_transaction.predicate.trim()
    ));
    fragment.push_str(&loop_transaction.text);
    fragment.push('\n');
    fragment.push_str(&format!("}} from {};\n", loop_transaction.state_name));
    fragment.push('\n');
    fragment.push_str(&format!(
        "state {} ({LISMA_TRUE}) {{\n",
        loop_transaction.state_name
    ));
    fragment.push_str(state_text);
    fragment.push('\n');
    fragment.push_str(&format!("}} from {pseudo_state_name};\n"));
    fragment.push('\n');
    fragment
}

fn create_transaction_key(target_state_name: &str, predicate: &str) -> String {
    let predicate = predicate.trim();
    let predicate = if predicate.is_empty() {
        LISMA_TRUE
    } else {
        predicate
    };
    format!("{} ({})", target_state_name.trim(), predicate)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state(name: &str, text: &str) -> BlueprintState {
        BlueprintState {
            canvas_position_x: 0.0,
            canvas_position_y: 0.0,
            name: name.to_string(),
            text: text.to_string(),
        }
    }

    fn tx(start: &str, end: &str, predicate: &str) -> BlueprintTransaction {
        BlueprintTransaction {
            start_state_name: start.to_string(),
            end_state_name: end.to_string(),
            predicate: predicate.to_string(),
            alias: String::new(),
        }
    }

    #[test]
    fn state_blocks_are_generated_with_correct_line_regions() {
        let model = BlueprintModel {
            main: state(MAIN_STATE, "main body"),
            init: state(INIT_STATE, ""),
            states: vec![state("A", "a body"), state("B", "b body")],
            transactions: vec![tx("Main", "A", ""), tx("Main", "B", "x > 1")],
            loop_transactions: Vec::new(),
        };

        let result = to_lisma_text(&model);

        assert_eq!(
            result.full_text,
            "main body\nstate A (1 > 0) {\na body\n} from Main;\n\nstate B (x > 1) {\nb body\n} from Main;\n\n"
        );
        assert_eq!(
            result.regions,
            vec![
                CodeRegion {
                    name: "A".into(),
                    start_line: 2,
                    end_line: 4
                },
                CodeRegion {
                    name: "B".into(),
                    start_line: 6,
                    end_line: 8
                },
            ]
        );
    }

    #[test]
    fn transactions_to_the_same_state_with_the_same_predicate_are_merged() {
        let model = BlueprintModel {
            main: state(MAIN_STATE, ""),
            init: state(INIT_STATE, ""),
            states: vec![state("A", "a body")],
            transactions: vec![tx("Main", "A", ""), tx("init", "A", "")],
            loop_transactions: Vec::new(),
        };

        let result = to_lisma_text(&model);
        assert!(result.full_text.contains("} from Main,init;"));
        assert_eq!(result.regions.len(), 1);
    }

    #[test]
    fn state_blocks_appear_in_first_transaction_order() {
        let model = BlueprintModel {
            main: state(MAIN_STATE, ""),
            init: state(INIT_STATE, ""),
            states: vec![state("A", ""), state("B", "")],
            transactions: vec![tx("Main", "B", ""), tx("Main", "A", "")],
            loop_transactions: Vec::new(),
        };

        let result = to_lisma_text(&model);
        let b_index = result.full_text.find("state B (").unwrap();
        let a_index = result.full_text.find("state A (").unwrap();
        assert!(b_index < a_index);
    }

    #[test]
    fn loop_transaction_generates_pseudo_state_and_region() {
        let model = BlueprintModel {
            main: state(MAIN_STATE, "main body"),
            init: state(INIT_STATE, ""),
            states: vec![state("A", "a body")],
            transactions: vec![tx("Main", "A", "")],
            loop_transactions: vec![BlueprintLoopTransaction {
                state_name: "A".to_string(),
                predicate: "p > 0".to_string(),
                alias: String::new(),
                text: "loop body".to_string(),
            }],
        };

        let result = to_lisma_text(&model);

        assert_eq!(
            result.full_text,
            "main body\nstate A (1 > 0) {\na body\n} from Main;\n\nstate A_pseudo_1 (p > 0) {\nloop body\n} from A;\n\nstate A (1 > 0) {\na body\n} from A_pseudo_1;\n\n\n\n\n"
        );
        assert_eq!(
            result.regions,
            vec![
                CodeRegion {
                    name: "A".into(),
                    start_line: 2,
                    end_line: 4
                },
                CodeRegion {
                    name: "A".into(),
                    start_line: 6,
                    end_line: 13
                },
            ]
        );
    }

    #[test]
    fn fragment_name_by_line_maps_lines_to_owning_fragment() {
        let model = BlueprintModel {
            main: state(MAIN_STATE, "main body"),
            init: state(INIT_STATE, ""),
            states: vec![state("A", "a body"), state("B", "b body")],
            transactions: vec![tx("Main", "A", ""), tx("Main", "B", "x > 1")],
            loop_transactions: Vec::new(),
        };

        let result = to_lisma_text(&model);
        assert_eq!(result.fragment_name_by_line(2), "A");
        assert_eq!(result.fragment_name_by_line(4), "A");
        assert_eq!(result.fragment_name_by_line(6), "B");
        assert_eq!(result.fragment_name_by_line(8), "B");
        assert_eq!(
            result.fragment_name_by_line(1),
            LismaTextModel::DEFAULT_FRAGMENT_NAME
        );
        assert_eq!(
            result.fragment_name_by_line(5),
            LismaTextModel::DEFAULT_FRAGMENT_NAME
        );
        assert_eq!(
            result.fragment_name_by_line(99),
            LismaTextModel::DEFAULT_FRAGMENT_NAME
        );
    }

    #[test]
    fn empty_model_produces_only_main_text() {
        let result = to_lisma_text(&BlueprintModel::empty());
        assert_eq!(result.full_text, "\n");
        assert!(result.regions.is_empty());
    }

    #[test]
    fn json_round_trip() {
        let model = BlueprintModel {
            main: BlueprintState {
                canvas_position_x: 10.0,
                canvas_position_y: 10.0,
                name: MAIN_STATE.to_string(),
                text: "main body".to_string(),
            },
            init: BlueprintState {
                canvas_position_x: 10.0,
                canvas_position_y: 100.0,
                name: INIT_STATE.to_string(),
                text: "init body".to_string(),
            },
            states: vec![
                BlueprintState {
                    canvas_position_x: 50.0,
                    canvas_position_y: 200.0,
                    name: "State A".to_string(),
                    text: "body A".to_string(),
                },
                BlueprintState {
                    canvas_position_x: 200.0,
                    canvas_position_y: 150.0,
                    name: "State B".to_string(),
                    text: "body B".to_string(),
                },
            ],
            transactions: vec![BlueprintTransaction {
                start_state_name: "State A".to_string(),
                end_state_name: "State B".to_string(),
                predicate: "condition X".to_string(),
                alias: "alias X".to_string(),
            }],
            loop_transactions: vec![BlueprintLoopTransaction {
                state_name: "State A".to_string(),
                predicate: "loop condition".to_string(),
                alias: "loop alias".to_string(),
                text: "loop body".to_string(),
            }],
        };

        let serialized = model.to_json();
        assert!(serialized.contains("\"canvasPositionX\":50.0"));
        assert!(serialized.contains("\"loopTransactions\""));

        let deserialized = BlueprintModel::from_json(&serialized).unwrap();
        assert_eq!(deserialized, model);
    }

    #[test]
    fn json_ignores_unknown_keys_and_missing_alias() {
        let json = r#"{
            "main": {"canvasPositionX": 1.0, "canvasPositionY": 2.0, "name": "Main", "text": ""},
            "init": {"canvasPositionX": 3.0, "canvasPositionY": 4.0, "name": "init", "text": ""},
            "states": [],
            "transactions": [{"startStateName": "a", "endStateName": "b", "predicate": "p"}],
            "loopTransactions": [],
            "futureKey": {"nested": true}
        }"#;
        let model = BlueprintModel::from_json(json).unwrap();
        assert_eq!(model.transactions[0].alias, "");
        assert_eq!(model.main.canvas_position_x, 1.0);
    }
}
