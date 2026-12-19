use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelFile {
    pub path: String,
    pub sha256: String,
    pub size: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LocalModel {
    pub id: String,
    pub repo: String,
    pub default: bool,
    pub files: Vec<ModelFile>,
}

/// Free Hugging Face ONNX catalog. Default STT is `parakeet:v3`.
pub fn local_model_catalog() -> Vec<LocalModel> {
    vec![
        LocalModel {
            id: "parakeet:v3".into(),
            repo: "istupakov/parakeet-tdt-0.6b-v3-onnx".into(),
            default: true,
            files: vec![
                ModelFile {
                    path: "encoder-model.int8.onnx".into(),
                    sha256: "e8d4ad9e39f32d3fa75d7b688bd125fb9e4e471f84ef633254d8407982c80642"
                        .into(),
                    size: 636386400,
                },
                ModelFile {
                    path: "decoder_joint-model.int8.onnx".into(),
                    sha256: "f47653b884df8e3ff8fb8153140398c2e3cbc76ef90d1265e2051041e6822c2c"
                        .into(),
                    size: 30045854,
                },
                ModelFile {
                    path: "nemo128.onnx".into(),
                    sha256: "52a876971ab68a567d3654ae5790234601146ca2808381204e00fdc5b99a3c07"
                        .into(),
                    size: 138778,
                },
            ],
        },
        LocalModel {
            id: "whisper:small".into(),
            repo: "onnx-community/whisper-small".into(),
            default: false,
            files: vec![
                ModelFile {
                    path: "onnx/encoder_model_int8.onnx".into(),
                    sha256: "2601c9eb2d345c5916d4576d36f663a7c96589740fb2273828c48c3fc2c7db75"
                        .into(),
                    size: 92326127,
                },
                ModelFile {
                    path: "onnx/decoder_model_int8.onnx".into(),
                    sha256: "0486afa8eb464bf2210d07aca0cb3f5d91d3f2f01cbe47f9f1e6ff9122abaaf6"
                        .into(),
                    size: 155989346,
                },
            ],
        },
        LocalModel {
            id: "whisper:turbo".into(),
            repo: "onnx-community/whisper-large-v3-turbo".into(),
            default: false,
            files: vec![
                ModelFile {
                    path: "onnx/encoder_model_int8.onnx".into(),
                    sha256: "e44c0d5cfcc6ad283011602a738fa28dfa1ad7f7540c9503205479072a9cc1ef"
                        .into(),
                    size: 644822094,
                },
                ModelFile {
                    path: "onnx/decoder_model_int8.onnx".into(),
                    sha256: "dacc6ea7994f1f669b8d477fd2043a77703e15fae16d7b748fde235748170057"
                        .into(),
                    size: 439684851,
                },
            ],
        },
        LocalModel {
            id: "canary:180m-flash".into(),
            repo: "istupakov/canary-180m-flash-onnx".into(),
            default: false,
            files: vec![
                ModelFile {
                    path: "encoder-model.int8.onnx".into(),
                    sha256: "fdac848497bac4066b30d10f13246063e8fcc65407bcc27d1332ec8beff6f579"
                        .into(),
                    size: 133449056,
                },
                ModelFile {
                    path: "decoder-model.int8.onnx".into(),
                    sha256: "ee46ef52e0c998483814808e6fac5e7bb004e1356aadd478b237fb15798fc5bd"
                        .into(),
                    size: 85230868,
                },
            ],
        },
    ]
}

pub fn find_model(id: &str) -> Option<LocalModel> {
    local_model_catalog().into_iter().find(|m| m.id == id)
}

pub fn default_model() -> LocalModel {
    local_model_catalog()
        .into_iter()
        .find(|m| m.default)
        .expect("catalog has a default")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalog_lists_free_local_models_with_hashes() {
        let cat = local_model_catalog();
        assert_eq!(cat.len(), 4);
        assert_eq!(default_model().id, "parakeet:v3");
        for model in cat {
            assert!(!model.files.is_empty());
            for file in model.files {
                assert_eq!(file.sha256.len(), 64);
            }
        }
        assert!(find_model("whisper:small").is_some());
        assert!(find_model("whisper:turbo").is_some());
        assert!(find_model("canary:180m-flash").is_some());
    }
}
