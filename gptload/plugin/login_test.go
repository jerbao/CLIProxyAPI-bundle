package nyra

import (
	"encoding/json"
	"net/http"
	"net/http/httptest"
	"strings"
	"testing"

	"github.com/gin-gonic/gin"

	"gpt-load/internal/channel"
	"gpt-load/internal/connection"
	"gpt-load/internal/extension"
	"gpt-load/internal/state"
)

func groupsAPI(t *testing.T, groups ...state.GroupConfig) *api {
	t.Helper()
	manager := state.NewManager()
	if _, err := manager.Publish(state.CompileInput{ChannelRegistry: channel.NewRegistry(), Groups: groups}); err != nil {
		t.Fatal(err)
	}
	return &api{deps: extension.Deps{Manager: manager}}
}

func group(id uint, channelID, connectionType string) state.GroupConfig {
	return state.GroupConfig{ID: id, Name: "g", ChannelID: channel.ID(channelID), ConnectionType: connectionType, Params: json.RawMessage(`{}`), Enabled: true}
}

func uptr(v uint) *uint { return &v }

func serveStage(handler gin.HandlerFunc, method, stage, body string) *httptest.ResponseRecorder {
	gin.SetMode(gin.TestMode)
	engine := gin.New()
	engine.Handle(method, "/login/:stage", handler)
	rec := httptest.NewRecorder()
	engine.ServeHTTP(rec, httptest.NewRequest(method, "/login/"+stage, strings.NewReader(body)))
	return rec
}

func TestPickGroup(t *testing.T) {
	a := groupsAPI(t,
		group(1, "anthropic", connection.APIKey),
		group(8, "claude", connection.Subscription),
		group(5, "claude", connection.Subscription),
		group(9, "codex", connection.Subscription),
	)
	cases := []struct {
		name      string
		family    string
		requested *uint
		want      uint
		ok        bool
	}{
		{"unknown family", "nope", nil, 0, false},
		{"empty family", "", nil, 0, false},
		{"lowest id wins", "claude", nil, 5, true},
		{"requested group of the family", "claude", uptr(8), 8, true},
		{"requested group does not exist", "claude", uptr(77), 0, false},
		{"requested group is another family", "claude", uptr(9), 0, false},
		{"requested group is not a subscription", "claude", uptr(1), 0, false},
		{"anthropic api_key group is never picked", "claude", nil, 5, true},
		{"codex", "codex", nil, 9, true},
		{"gemini has no group", "gemini", nil, 0, false},
	}
	for _, c := range cases {
		got, ok := a.pickGroup(c.family, c.requested)
		if got != c.want || ok != c.ok {
			t.Errorf("%s: pickGroup = (%d, %v), want (%d, %v)", c.name, got, ok, c.want, c.ok)
		}
	}
}

func TestPickGroupWithoutSnapshot(t *testing.T) {
	a := &api{deps: extension.Deps{Manager: state.NewManager()}}
	if id, ok := a.pickGroup("claude", nil); ok || id != 0 {
		t.Fatalf("pickGroup = (%d, %v)", id, ok)
	}
}

func TestLoginsPutGetDrop(t *testing.T) {
	var l logins
	if _, ok := l.get("s1"); ok {
		t.Fatal("zero value must be empty")
	}
	l.drop("s1")
	l.put("s1", 4)
	l.put("s2", 6)
	if id, ok := l.get("s1"); !ok || id != 4 {
		t.Fatalf("s1 = (%d, %v)", id, ok)
	}
	l.put("s1", 5)
	if id, _ := l.get("s1"); id != 5 {
		t.Fatalf("put must overwrite, got %d", id)
	}
	l.drop("s1")
	if _, ok := l.get("s1"); ok {
		t.Fatal("s1 survived drop")
	}
	if id, ok := l.get("s2"); !ok || id != 6 {
		t.Fatalf("drop touched s2: (%d, %v)", id, ok)
	}
}

func TestStrictBodyRejectsUnknownFieldAndGarbage(t *testing.T) {
	gin.SetMode(gin.TestMode)
	run := func(body string) (bool, int, loginRequest) {
		rec := httptest.NewRecorder()
		c, _ := gin.CreateTestContext(rec)
		c.Request = httptest.NewRequest(http.MethodPost, "/", strings.NewReader(body))
		var req loginRequest
		ok := strictBody(c, &req)
		return ok, rec.Code, req
	}
	ok, _, req := run(`{"family":"claude","group_id":3}`)
	if !ok || req.Family != "claude" || req.GroupID == nil || *req.GroupID != 3 {
		t.Fatalf("valid body: ok=%v req=%+v", ok, req)
	}
	for name, body := range map[string]string{
		"unknown field": `{"family":"claude","extra":1}`,
		"trailing json": `{"family":"claude"}{"family":"codex"}`,
		"trailing junk": `{"family":"claude"} xx`,
		"not json":      `nope`,
		"empty":         ``,
		"wrong type":    `{"family":1}`,
	} {
		if ok, code, _ := run(body); ok || code != http.StatusBadRequest {
			t.Errorf("%s: ok=%v code=%d", name, ok, code)
		}
	}
}

func TestLoginStartBadBodyIs400AndUnknownFamilyIs404(t *testing.T) {
	a := emptyAPI(t)
	for body, want := range map[string]int{
		`{"family":"claude","x":1}`: http.StatusBadRequest,
		`{"family":"bogus"}`:        http.StatusNotFound,
		`{"family":"claude"}`:       http.StatusNotFound,
	} {
		if rec := serve(a.loginStart, http.MethodPost, body); rec.Code != want {
			t.Errorf("%s: status %d body %s, want %d", body, rec.Code, rec.Body, want)
		}
	}
}

func TestLoginStageHandlersAnswer404ForUnknownStage(t *testing.T) {
	a := emptyAPI(t)
	for name, tc := range map[string]struct {
		handler gin.HandlerFunc
		method  string
		body    string
	}{
		"callback":              {a.loginCallback, http.MethodPost, `{"callback_url":"http://x"}`},
		"callback garbage body": {a.loginCallback, http.MethodPost, `garbage`},
		"poll":                  {a.loginPoll, http.MethodPost, ``},
		"cancel":                {a.loginCancel, http.MethodDelete, ``},
	} {
		rec := serveStage(tc.handler, tc.method, "ghost", tc.body)
		if rec.Code != http.StatusNotFound || !strings.Contains(rec.Body.String(), "unknown login") {
			t.Errorf("%s: status %d body %s", name, rec.Code, rec.Body)
		}
	}
}

func TestLoginCallbackKnownStageChecksBodyBeforeService(t *testing.T) {
	a := emptyAPI(t)
	a.logins.put("abc", 1)
	if rec := serveStage(a.loginCallback, http.MethodPost, "abc", `{"callback_url":"u","x":1}`); rec.Code != http.StatusBadRequest {
		t.Fatalf("status %d body %s", rec.Code, rec.Body)
	}
}
