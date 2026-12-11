package nyra

import (
	"encoding/json"
	"net/http"
	"net/http/httptest"
	"path/filepath"
	"strings"
	"testing"
	"time"

	"github.com/gin-gonic/gin"

	"gpt-load/internal/accessquota"
	"gpt-load/internal/catalog"
	"gpt-load/internal/channel"
	"gpt-load/internal/control"
	"gpt-load/internal/extension"
	"gpt-load/internal/health"
	"gpt-load/internal/state"
	"gpt-load/internal/subscription"
	subscriptionproviders "gpt-load/internal/subscription/providers"
	subscriptionruntime "gpt-load/internal/subscription/runtime"
	"gpt-load/internal/testutil/encryptiontest"
	"gpt-load/internal/testutil/sqlitetest"
)

// patchFixture is a real control.Service over sqlite with one codex subscription credential.
type patchFixture struct {
	api     *api
	engine  *gin.Engine
	id      string
	account uint
	group   uint
}

func newPatchFixture(t *testing.T) *patchFixture {
	t.Helper()
	gin.SetMode(gin.TestMode)
	db := sqlitetest.OpenMigrated(t)
	manager := state.NewManager()
	registry := state.NewCredentialRegistry()
	channels := channel.NewRegistry()
	keys := encryptiontest.Service(t, "plugin-test-master-key-material-2026")
	if _, err := manager.Publish(state.CompileInput{}); err != nil {
		t.Fatal(err)
	}
	mutations := health.NewMutationCoordinator()
	runtime, err := subscriptionruntime.NewRuntime(channels, subscriptionproviders.Implementations()...)
	if err != nil {
		t.Fatal(err)
	}
	service := control.NewService(db, manager, registry, control.NewPriceRuntime(), &catalog.Runtime{}, nil, keys, nil,
		subscription.NewCredentialManager(db, keys, registry, mutations, runtime), nil, nil, nil,
		health.NewStatsStore(), mutations, nil, accessquota.NewRuntime(), channels)
	stage, err := service.ImportCredentialStage(t.Context(), channel.Codex,
		[]byte(`{"type":"codex","access_token":"a","refresh_token":"r","account_id":"acc","email":"e@example.com"}`))
	if err != nil {
		t.Fatal(err)
	}
	request := control.GroupCreateRequest{
		Name: new(string), ChannelID: channel.Codex, ConnectionType: "subscription",
		StagedCredentialIDs: []string{stage.StageID},
	}
	*request.Name = "g"
	request.Models.Set, request.Models.Values = true, []control.GroupModel{{ID: "gpt-5.2"}}
	created, err := service.CreateGroup(t.Context(), request)
	if err != nil {
		t.Fatal(err)
	}
	a := &api{deps: extension.Deps{Service: service, Manager: manager}, drain: &drainSet{}}
	a.drain.load(filepath.Join(t.TempDir(), drainingFile))
	accounts, err := a.list(t.Context())
	if err != nil || len(accounts) != 1 {
		t.Fatalf("accounts=%v err=%v", accounts, err)
	}
	engine := gin.New()
	engine.PATCH("/accounts/:id", a.updateAccount)
	return &patchFixture{api: a, engine: engine, id: accounts[0].ID, account: accounts[0].credentialID, group: created.GroupID}
}

func (f *patchFixture) patch(t *testing.T, body string) (int, account) {
	t.Helper()
	rec := httptest.NewRecorder()
	f.engine.ServeHTTP(rec, httptest.NewRequest(http.MethodPatch, "/accounts/"+f.id, strings.NewReader(body)))
	var got account
	_ = json.Unmarshal(rec.Body.Bytes(), &got)
	return rec.Code, got
}

func TestPatchAccountDrainingLifecycle(t *testing.T) {
	f := newPatchFixture(t)
	if code, got := f.patch(t, `{"draining":true}`); code != 200 || got.State != "draining" || !got.Enabled || !got.Draining || !f.api.drain.has(f.account) {
		t.Fatalf("draining:true -> %d %+v", code, got)
	}
	if code, got := f.patch(t, `{"enabled":true}`); code != 200 || got.State == "draining" || got.Draining || !got.Enabled || f.api.drain.has(f.account) {
		t.Fatalf("enabled:true must clear draining -> %d %+v", code, got)
	}
	f.patch(t, `{"draining":true}`)
	if code, got := f.patch(t, `{"draining":false}`); code != 200 || got.Draining || f.api.drain.has(f.account) {
		t.Fatalf("draining:false -> %d %+v", code, got)
	}
	f.patch(t, `{"draining":true}`)
	if code, got := f.patch(t, `{"enabled":false}`); code != 200 || got.State != "disabled" || got.Enabled || got.Draining || f.api.drain.has(f.account) {
		t.Fatalf("enabled:false must clear draining and disable at once -> %d %+v", code, got)
	}
	if code, _ := f.patch(t, `{"draining":true}`); code != http.StatusConflict || f.api.drain.has(f.account) {
		t.Fatalf("draining on a disabled account must be refused with 409, got %d", code)
	}
}

func TestPatchAccountDrainingPersistsAcrossRestart(t *testing.T) {
	f := newPatchFixture(t)
	f.patch(t, `{"draining":true}`)
	var reloaded drainSet
	reloaded.load(f.api.drain.path)
	if !reloaded.has(f.account) || reloaded.entries[f.account].GroupID != f.group {
		t.Fatalf("restart lost the draining set: %v", reloaded.entries)
	}
}

func TestSweepDrainingDisablesIdleCredentialThroughService(t *testing.T) {
	f := newPatchFixture(t)
	f.patch(t, `{"draining":true}`)
	f.api.sweepDraining(time.Now().Add(30 * time.Minute))
	if !f.api.drain.has(f.account) {
		t.Fatal("younger than the 1h default must stay draining")
	}
	f.api.sweepDraining(time.Now().Add(2 * time.Hour))
	accounts, err := f.api.list(t.Context())
	if err != nil || len(accounts) != 1 || accounts[0].Enabled || accounts[0].State != "disabled" || f.api.drain.has(f.account) {
		t.Fatalf("after ttl: %+v err=%v draining=%v", accounts, err, f.api.drain.has(f.account))
	}
}
