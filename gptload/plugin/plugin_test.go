package nyra

import (
	"net/http"
	"net/http/httptest"
	"reflect"
	"strconv"
	"strings"
	"testing"

	"github.com/gin-gonic/gin"

	"gpt-load/internal/channel"
	"gpt-load/internal/extension"
	"gpt-load/internal/platform/httproute"
	"gpt-load/internal/state"
)

func TestParseAccessKeyIDs(t *testing.T) {
	got := parseAccessKeyIDs(" 3, 5 ,abc,0,-1,,3,99999999999")
	if !reflect.DeepEqual(got, map[uint]struct{}{3: {}, 5: {}}) {
		t.Fatalf("ids = %v", got)
	}
	if len(parseAccessKeyIDs("")) != 0 {
		t.Fatal("empty list must stay empty")
	}
}

// setup returns the engine with the plugin routes bound; the key id comes from the X-Key header.
func setup(t *testing.T, env string) (*gin.Engine, []httproute.Module) {
	t.Helper()
	t.Setenv(accessKeyIDsEnv, env)
	manager := state.NewManager()
	if _, err := manager.Publish(state.CompileInput{ChannelRegistry: channel.NewRegistry()}); err != nil {
		t.Fatal(err)
	}
	deps := extension.Deps{
		Manager: manager,
		Module: func(name, namespace string, routes []httproute.Route) httproute.Module {
			return httproute.Module{Name: name, Routes: routes}
		},
		AccessKeyID: func(c *gin.Context) (uint, bool) {
			id, err := strconv.ParseUint(c.GetHeader("X-Key"), 10, 32)
			return uint(id), err == nil
		},
	}
	modules := (&plugin{}).Setup(deps)
	gin.SetMode(gin.TestMode)
	engine := gin.New()
	for _, module := range modules {
		for _, route := range module.Routes {
			for _, method := range route.Methods {
				engine.Handle(method, route.Path, route.Handlers...)
			}
		}
	}
	return engine, modules
}

func call(engine *gin.Engine, method, path, key, body string) *httptest.ResponseRecorder {
	req := httptest.NewRequest(method, path, strings.NewReader(body))
	if key != "" {
		req.Header.Set("X-Key", key)
	}
	rec := httptest.NewRecorder()
	engine.ServeHTTP(rec, req)
	return rec
}

func TestSetupEmptyAccessKeyListRegistersNoRoute(t *testing.T) {
	for _, env := range []string{"", " , ,x,0"} {
		engine, modules := setup(t, env)
		if modules != nil {
			t.Fatalf("env %q: modules = %v", env, modules)
		}
		if rec := call(engine, http.MethodGet, "/plugins/nyra/usage", "1", ""); rec.Code != http.StatusNotFound {
			t.Fatalf("env %q: status %d", env, rec.Code)
		}
	}
}

func TestSetupRegistersEightRoutesUnderNamespace(t *testing.T) {
	_, modules := setup(t, "1")
	if len(modules) != 1 || modules[0].Name != "nyra" {
		t.Fatalf("modules = %v", modules)
	}
	got := map[string]string{}
	for _, route := range modules[0].Routes {
		got[strings.Join(route.Methods, ",")+" "+route.Path] = route.Name
	}
	want := map[string]string{
		"GET /plugins/nyra/usage":                           "nyra.usage",
		"GET /plugins/nyra/usage/refresh":                   "nyra.usage.refresh",
		"GET /plugins/nyra/accounts":                        "nyra.accounts",
		"PATCH /plugins/nyra/accounts/:id":                  "nyra.accounts.update",
		"POST /plugins/nyra/accounts/login":                 "nyra.login.start",
		"POST /plugins/nyra/accounts/login/:stage/callback": "nyra.login.callback",
		"POST /plugins/nyra/accounts/login/:stage/poll":     "nyra.login.poll",
		"DELETE /plugins/nyra/accounts/login/:stage":        "nyra.login.cancel",
	}
	if !reflect.DeepEqual(got, want) {
		t.Fatalf("routes = %v", got)
	}
}

func TestRoutesAnswer403ForKeyOutsideTheList(t *testing.T) {
	engine, _ := setup(t, "4, 9")
	requests := []struct{ method, path, body string }{
		{http.MethodGet, "/plugins/nyra/usage", ""},
		{http.MethodGet, "/plugins/nyra/usage/refresh", ""},
		{http.MethodGet, "/plugins/nyra/accounts", ""},
		{http.MethodPatch, "/plugins/nyra/accounts/abc", `{"enabled":true}`},
	}
	for _, r := range requests {
		for name, key := range map[string]string{"unlisted": "5", "no key id": ""} {
			if rec := call(engine, r.method, r.path, key, r.body); rec.Code != http.StatusForbidden {
				t.Fatalf("%s %s (%s): status %d", r.method, r.path, name, rec.Code)
			}
		}
	}
}

func TestListedKeyReachesHandlers(t *testing.T) {
	engine, _ := setup(t, "4, 9")
	for _, key := range []string{"4", "9"} {
		rec := call(engine, http.MethodGet, "/plugins/nyra/usage", key, "")
		if rec.Code != http.StatusOK || !strings.Contains(rec.Body.String(), `"schema":1`) {
			t.Fatalf("key %s usage: %d %s", key, rec.Code, rec.Body)
		}
	}
	if rec := call(engine, http.MethodGet, "/plugins/nyra/accounts", "4", ""); rec.Code != http.StatusOK || strings.TrimSpace(rec.Body.String()) != `{"accounts":[]}` {
		t.Fatalf("accounts: %d %s", rec.Code, rec.Body)
	}
	if rec := call(engine, http.MethodPatch, "/plugins/nyra/accounts/abc", "4", `{"name":"x"}`); rec.Code != http.StatusNotFound {
		t.Fatalf("patch unknown id: %d %s", rec.Code, rec.Body)
	}
	if rec := call(engine, http.MethodPatch, "/plugins/nyra/accounts/abc", "4", `{}`); rec.Code != http.StatusBadRequest {
		t.Fatalf("patch bad body: %d %s", rec.Code, rec.Body)
	}
}
