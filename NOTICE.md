# Third-party material

Luma's own code is under the [GNU Affero General Public License v3.0](LICENSE).
The files below are not: they come from other people, or have terms of their
own.

| What | Where | Terms |
|---|---|---|
| Model weights: n2n (drum onsets) and the bar classifier, trained by Julian Allchin | downloaded by `scripts/models/fetch`, listed in `backend/python/weights.json` | [Luma Model License 1.0](backend/python/MODEL-LICENSE.md): for use in Luma only. n2n was trained on the [Expanded Groove MIDI Dataset](https://magenta.tensorflow.org/datasets/e-gmd) (Callender et al., Google Magenta), CC BY 4.0 |
| Luma fixture library | `resources/fixture-library/`, `harness/fixture-specs/` | CC0 1.0, from [lumashow/fixtures](https://github.com/lumashow/fixtures) |
| Inter typeface (rsms/inter v4.1) | `assets/fonts/` | SIL Open Font License 1.1, [`assets/fonts/OFL.txt`](assets/fonts/OFL.txt) |
| Floor materials | `resources/meshes/floors/` | CC0 1.0, from Poly Haven and ambientCG; see [its LICENSE.md](resources/meshes/floors/LICENSE.md) |
| The crowd's people | `app/crates/crowd/assets/crowd.bin` | Bodies from Meta's [MHR](https://github.com/facebookresearch/MHR), Apache 2.0. Hair, hats, shoes and some of the clothes from the [MakeHuman community's asset packs](https://static.makehumancommunity.org/assets/assetpacks.html), in their CC0 1.0 editions. Their movement was made for Luma |
| Service marks (Lobe Icons) | `app/crates/chat/assets/services/`, `app/crates/onboarding/assets/` | MIT, license beside them; each mark belongs to its owner |
| Nucleo icons | `app/crates/ui-base/assets/nucleo/` | [Nucleo license](https://nucleoapp.com/license). Not covered by Luma's license: you may not reuse or redistribute them outside this project |
| consonance-ACE | `backend/python/consonance-ACE` (submodule) | MIT |

Rust and Python dependencies are fetched at build time under their own
licenses. So are the pretrained models the analysis workers download on
first use; two of them are licensed for non-commercial use only:
[MERT-v1-95M](https://huggingface.co/m-a-p/MERT-v1-95M) (CC BY-NC 4.0) and
Essentia's [Discogs-EffNet](https://essentia.upf.edu/models.html) (CC BY-NC-SA 4.0).
