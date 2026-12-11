# GPT-Load bundle

GPT-Load plus the `nyra` plugin, built as one image per upstream release.

- `patches/0001-extension-points.patch`: adds `internal/extension` (route modules and a `/v1/models` post-processor) and a blank import of the plugin. Applied with `git apply`; a failure stops the build.
- `plugin/`: Go package `gpt-load/plugins/nyra`, copied into the GPT-Load tree at build time. `plugin/VERSION` is the plugin version used in the image tag.
- `Dockerfile`: clones the upstream tag, applies the patch, builds with `CGO_ENABLED=0`, and runs `smoke.sh` in the `smoke` target.
- Image tag: `<upstream tag>-p<plugin version>`, for example `v2.0.0-rc.69-p0.1.0`.

## HTTP surface

All routes sit under `/plugins/nyra/`, need a GPT-Load AccessKey (`Authorization: Bearer`), and answer 403 unless the key id is in `GPTLOAD_PLUGIN_NYRA_ACCESS_KEY_IDS` (comma list). With an empty list no route is registered (404).

| Route | Result |
| --- | --- |
| `GET /usage`, `GET /usage/refresh` | schema 1 quota body, families `claude`, `codex`, `gemini` |
| `GET /accounts` | account list |
| `PATCH /accounts/{id}` | `{"name"?, "enabled"?}`, returns the account |
| `POST /accounts/login` | `{"family":"claude, codex or gemini","group_id"?}`, starts OAuth, returns `stage_id` and `authorization_url` |
| `POST /accounts/login/{stage}/callback` | `{"callback_url"}`, the URL the browser landed on; `status` becomes `connected` |
| `POST /accounts/login/{stage}/poll` | device flow poll |
| `DELETE /accounts/login/{stage}` | cancel |

`GET /v1/models` (OpenAI and Claude format) gains a `pricing` object per priced model, in USD per token.

## Local build

```sh
docker build --target smoke -f gptload/Dockerfile .
docker build --build-arg GPTLOAD_TAG=v2.0.0-rc.69 -f gptload/Dockerfile -t gpt-load-bundle .
```
