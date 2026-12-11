package nyra

import (
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"net/http"
	"net/http/httptest"
	"strings"
	"testing"
	"time"

	"github.com/gin-gonic/gin"

	"gpt-load/internal/channel"
	"gpt-load/internal/control"
	"gpt-load/internal/extension"
	"gpt-load/internal/state"
)

func fp(v float64) *float64 { return &v }
func ip(v int64) *int64     { return &v }

func item(name, email string) control.CredentialItemResponse {
	it := control.CredentialItemResponse{CredentialID: 7, Name: name, ConfiguredStatus: "active"}
	it.Account.Email = email
	return it
}

func withWindows(it control.CredentialItemResponse, windows ...control.ObservationQuotaWindow) control.CredentialItemResponse {
	it.Observation = &control.CredentialObservationResponse{Snapshot: &control.CredentialObservationSnapshot{QuotaWindows: windows}}
	return it
}

func TestAccountIDIsSha256HexPrefixOfFamilyGroupCredential(t *testing.T) {
	sum := sha256.Sum256([]byte("claude:3:12"))
	if got, want := accountID("claude", 3, 12), hex.EncodeToString(sum[:])[:20]; got != want || len(got) != 20 {
		t.Fatalf("accountID = %s, want %s", got, want)
	}
	if accountID("claude", 3, 12) == accountID("codex", 3, 12) || accountID("claude", 3, 12) == accountID("claude", 12, 3) {
		t.Fatal("family or group/credential order does not change the id")
	}
}

func TestChannelFamilyMapping(t *testing.T) {
	want := map[string]string{"claude": "claude", "codex": "codex", "antigravity": "gemini"}
	if len(channelFamily) != len(want) {
		t.Fatalf("channelFamily = %v", channelFamily)
	}
	for k, v := range want {
		if channelFamily[k] != v {
			t.Fatalf("channelFamily[%s] = %s, want %s", k, channelFamily[k], v)
		}
	}
	if string(channel.Antigravity) != "antigravity" || string(channel.Claude) != "claude" || string(channel.Codex) != "codex" {
		t.Fatal("upstream channel ids changed")
	}
}

func TestBuildAccountLabel(t *testing.T) {
	id := accountID("codex", 1, 7)
	cases := []struct {
		name, email, want string
	}{
		{"main", "a@b.c", "main"},
		{"", "a@b.c", "a@b.c"},
		{"", "", "Codex " + id[:6]},
	}
	for _, c := range cases {
		if got := buildAccount("codex", 1, item(c.name, c.email), false).Label; got != c.want {
			t.Fatalf("label(%q,%q) = %q, want %q", c.name, c.email, got, c.want)
		}
	}
	if got := buildAccount("gemini", 1, item("", ""), false).Label; got != "Gemini "+accountID("gemini", 1, 7)[:6] {
		t.Fatalf("gemini label = %q", got)
	}
}

func TestBuildAccountState(t *testing.T) {
	account := func(scope string, util *float64, resetMS *int64) control.ObservationQuotaWindow {
		return control.ObservationQuotaWindow{Label: "w", Scope: scope, Utilization: util, ResetAtMS: resetMS}
	}
	t0, t1 := int64(1_700_000_000_000), int64(1_700_003_600_000)
	disabled := withWindows(item("n", ""), account("account", fp(1), ip(t0)))
	disabled.ConfiguredStatus = "disabled"
	unavailableErr := item("n", "")
	unavailableErr.Observation = &control.CredentialObservationResponse{LastErrorCode: "auth_failed"}
	auth := func(it control.CredentialItemResponse, st state.CredentialAuthState, code string) control.CredentialItemResponse {
		it.AuthState, it.AuthErrorCode = string(st), code
		return it
	}
	reauth := state.CredentialAuthStateReauthorizationRequired
	limitedWin := account("account", fp(1), ip(t0))
	cases := []struct {
		name       string
		item       control.CredentialItemResponse
		state      string
		reason     string
		resetsAt   string
		enabled    bool
		wantWindow int
	}{
		{"disabled beats limited", disabled, "disabled", "", time.UnixMilli(t0).UTC().Format(time.RFC3339), false, 1},
		{"no observation", item("n", ""), "unavailable", "no observation yet", "", true, 0},
		{"observation without snapshot keeps error code", unavailableErr, "unavailable", "auth_failed", "", true, 0},
		{"ready with no windows", withWindows(item("n", "")), "ready", "", "", true, 0},
		{"account window just below 1", withWindows(item("n", ""), account("account", fp(0.99), ip(t0))), "ready", "", "", true, 1},
		{"account window at 1", withWindows(item("n", ""), account("account", fp(1), ip(t0))), "limited", "", time.UnixMilli(t0).UTC().Format(time.RFC3339), true, 1},
		{"non-account scope at 1 does not limit", withWindows(item("n", ""), account("model", fp(1.5), ip(t0))), "ready", "", "", true, 1},
		{"latest reset among limited windows", withWindows(item("n", ""), account("account", fp(1), ip(t1)), account("account", fp(2), ip(t0))), "limited", "", time.UnixMilli(t1).UTC().Format(time.RFC3339), true, 2},
		{"limited window without reset", withWindows(item("n", ""), account("account", fp(1), nil)), "limited", "", "", true, 1},
		{"reauth required without observation", auth(item("n", ""), reauth, "refresh_rejected"), "reauth_required", "refresh_rejected", "", true, 0},
		{"reauth required keeps windows", auth(withWindows(item("n", ""), account("account", fp(0.5), ip(t0))), reauth, "refresh_rejected"), "reauth_required", "refresh_rejected", "", true, 1},
		{"reauth required over limited keeps resets_at", auth(withWindows(item("n", ""), limitedWin), reauth, "refresh_rejected"), "reauth_required", "refresh_rejected", time.UnixMilli(t0).UTC().Format(time.RFC3339), true, 1},
		{"reauth required overrides observation error code", auth(unavailableErr, reauth, "refresh_rejected"), "reauth_required", "refresh_rejected", "", true, 0},
		{"reauth required with empty error code clears reason", auth(unavailableErr, reauth, ""), "reauth_required", "", "", true, 0},
		{"disabled beats reauth required", auth(disabled, reauth, "refresh_rejected"), "disabled", "", time.UnixMilli(t0).UTC().Format(time.RFC3339), false, 1},
		{"auth ready keeps limited", auth(withWindows(item("n", ""), limitedWin), state.CredentialAuthStateReady, ""), "limited", "", time.UnixMilli(t0).UTC().Format(time.RFC3339), true, 1},
		{"auth refreshing keeps ready", auth(withWindows(item("n", "")), state.CredentialAuthStateRefreshing, "x"), "ready", "", "", true, 0},
		{"auth outcome unknown keeps unavailable", auth(item("n", ""), state.CredentialAuthStateOutcomeUnknown, "x"), "unavailable", "no observation yet", "", true, 0},
	}
	for _, c := range cases {
		got := buildAccount("claude", 1, c.item, false)
		if got.State != c.state || got.Reason != c.reason || got.ResetsAt != c.resetsAt || got.Enabled != c.enabled || len(got.Windows) != c.wantWindow {
			t.Fatalf("%s: state=%q reason=%q resets=%q enabled=%v windows=%d; want %q %q %q %v %d",
				c.name, got.State, got.Reason, got.ResetsAt, got.Enabled, len(got.Windows), c.state, c.reason, c.resetsAt, c.enabled, c.wantWindow)
		}
	}
}

func TestBuildAccountDoesNotInventZeros(t *testing.T) {
	got := buildAccount("claude", 1, withWindows(item("n", ""),
		control.ObservationQuotaWindow{Label: "no data", Scope: "account"},
		control.ObservationQuotaWindow{Label: "real zero", Scope: "model", Utilization: fp(0)},
		control.ObservationQuotaWindow{Label: "half", Scope: "account", Utilization: fp(0.5), ResetAtMS: ip(1_700_000_000_000)},
	), false)
	if got.State != "ready" {
		t.Fatalf("state = %s", got.State)
	}
	raw, _ := json.Marshal(got.Windows)
	want := `[{"label":"no data","scope":"account"},{"label":"real zero","used_percent":0,"scope":"model"},{"label":"half","used_percent":50,"resets_at":"2023-11-14T22:13:20Z","scope":"account"}]`
	if string(raw) != want {
		t.Fatalf("windows = %s\nwant %s", raw, want)
	}
	if empty := buildAccount("claude", 1, item("n", ""), false); empty.Windows == nil {
		t.Fatal("windows must be [] not null")
	}
}

func TestUsageBodyAlwaysHasThreeFamiliesAndHidesFamilyField(t *testing.T) {
	at := time.Date(2026, 12, 10, 12, 0, 0, 0, time.UTC)
	raw, _ := json.Marshal(usageBody(nil, at))
	if string(raw) != `{"fetched_at":"2026-12-10T12:00:00Z","providers":{"claude":{"accounts":[]},"codex":{"accounts":[]},"gemini":{"accounts":[]}},"schema":1}` {
		t.Fatalf("empty body = %s", raw)
	}
	body := usageBody([]account{
		buildAccount("gemini", 2, item("g", ""), false),
		buildAccount("claude", 1, item("c", ""), false),
	}, at)
	var parsed struct {
		Providers map[string]struct {
			Accounts []map[string]any `json:"accounts"`
		} `json:"providers"`
	}
	raw, _ = json.Marshal(body)
	if err := json.Unmarshal(raw, &parsed); err != nil {
		t.Fatal(err)
	}
	if len(parsed.Providers["claude"].Accounts) != 1 || len(parsed.Providers["gemini"].Accounts) != 1 || len(parsed.Providers["codex"].Accounts) != 0 {
		t.Fatalf("providers = %s", raw)
	}
	if _, has := parsed.Providers["gemini"].Accounts[0]["family"]; has {
		t.Fatal("family leaked into the schema 1 account")
	}
}

func TestFormatMS(t *testing.T) {
	if formatMS(nil) != "" || formatMS(ip(1_700_000_000_000)) != "2023-11-14T22:13:20Z" {
		t.Fatal("formatMS")
	}
}

// emptyAPI has a published snapshot with no subscription group, so no control.Service call is made.
func emptyAPI(t *testing.T) *api {
	t.Helper()
	manager := state.NewManager()
	if _, err := manager.Publish(state.CompileInput{ChannelRegistry: channel.NewRegistry()}); err != nil {
		t.Fatal(err)
	}
	return &api{deps: extension.Deps{Manager: manager}}
}

func serve(handler gin.HandlerFunc, method, body string) *httptest.ResponseRecorder {
	gin.SetMode(gin.TestMode)
	engine := gin.New()
	engine.Handle(method, "/accounts/:id", handler)
	rec := httptest.NewRecorder()
	engine.ServeHTTP(rec, httptest.NewRequest(method, "/accounts/abc", strings.NewReader(body)))
	return rec
}

func TestUpdateAccountRejectsInvalidBodyWith400(t *testing.T) {
	a := emptyAPI(t)
	for name, body := range map[string]string{
		"not json":      `nope`,
		"empty body":    ``,
		"empty object":  `{}`,
		"unknown field": `{"name":"x","extra":1}`,
		"wrong type":    `{"enabled":"yes"}`,
		"trailing json": `{"name":"x"}{"name":"y"}`,
	} {
		if rec := serve(a.updateAccount, http.MethodPatch, body); rec.Code != http.StatusBadRequest {
			t.Fatalf("%s: status %d body %s", name, rec.Code, rec.Body)
		}
	}
}

func TestUpdateAccountUnknownIDIs404(t *testing.T) {
	rec := serve(emptyAPI(t).updateAccount, http.MethodPatch, `{"enabled":false}`)
	if rec.Code != http.StatusNotFound || !strings.Contains(rec.Body.String(), "unknown account") {
		t.Fatalf("status %d body %s", rec.Code, rec.Body)
	}
}

func TestListWithoutSnapshotIs500(t *testing.T) {
	a := &api{deps: extension.Deps{Manager: state.NewManager()}}
	if rec := serve(a.accounts, http.MethodGet, ""); rec.Code != http.StatusInternalServerError {
		t.Fatalf("status %d body %s", rec.Code, rec.Body)
	}
}
