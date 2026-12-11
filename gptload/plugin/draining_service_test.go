package nyra

import (
	"encoding/json"
	"fmt"
	"net/http"
	"net/http/httptest"
	"path/filepath"
	"strings"
	"sync"
	"testing"
	"time"

	"github.com/gin-gonic/gin"
	"gorm.io/gorm"

	"gpt-load/internal/accessquota"
	"gpt-load/internal/catalog"
	"gpt-load/internal/channel"
	"gpt-load/internal/control"
	"gpt-load/internal/extension"
	"gpt-load/internal/health"
	"gpt-load/internal/state"
	"gpt-load/internal/storage/models"
	"gpt-load/internal/subscription"
	subscriptionproviders "gpt-load/internal/subscription/providers"
	subscriptionruntime "gpt-load/internal/subscription/runtime"
	"gpt-load/internal/testutil/encryptiontest"
	"gpt-load/internal/testutil/sqlitetest"
)

// patchFixture is a real control.Service over sqlite with one codex subscription credential.
type patchFixture struct {
	api      *api
	engine   *gin.Engine
	id       string
	account  uint
	group    uint
	others   []account
	db       *gorm.DB
	registry *state.CredentialRegistry
}

// newPatchFixture builds one group with two credentials; the target is the first, the other keeps serving.
func newPatchFixture(t *testing.T) *patchFixture { return newPatchFixtureGroups(t, 2) }

// newPatchFixtureGroups creates one group per entry of sizes with that many credentials each.
// The target is the first account of the first group; every other account lands in others.
func newPatchFixtureGroups(t *testing.T, sizes ...int) *patchFixture {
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
	var firstGroup uint
	total := 0
	for g, size := range sizes {
		var stages []string
		for range size {
			total++
			stage, err := service.ImportCredentialStage(t.Context(), channel.Codex,
				[]byte(fmt.Sprintf(`{"type":"codex","access_token":"a%d","refresh_token":"r%d","account_id":"acc%d","email":"e%d@example.com"}`, total, total, total, total)))
			if err != nil {
				t.Fatal(err)
			}
			stages = append(stages, stage.StageID)
		}
		request := control.GroupCreateRequest{
			Name: new(string), ChannelID: channel.Codex, ConnectionType: "subscription",
			StagedCredentialIDs: stages, ConfirmSameTarget: true,
		}
		*request.Name = fmt.Sprintf("g%d", g)
		request.Models.Set, request.Models.Values = true, []control.GroupModel{{ID: "gpt-5.2"}}
		created, err := service.CreateGroup(t.Context(), request)
		if err != nil {
			t.Fatal(err)
		}
		if g == 0 {
			firstGroup = created.GroupID
		}
	}
	a := &api{deps: extension.Deps{Service: service, Manager: manager}, drain: &drainSet{}}
	a.drain.load(filepath.Join(t.TempDir(), drainingFile))
	accounts, err := a.list(t.Context())
	if err != nil || len(accounts) != total {
		t.Fatalf("accounts=%v err=%v", accounts, err)
	}
	f := &patchFixture{api: a, group: firstGroup, db: db, registry: registry}
	for _, acc := range accounts {
		if f.id == "" && acc.groupID == firstGroup {
			f.id, f.account = acc.ID, acc.credentialID
		} else {
			f.others = append(f.others, acc)
		}
	}
	engine := gin.New()
	engine.PATCH("/accounts/:id", a.updateAccount)
	f.engine = engine
	return f
}

func (f *patchFixture) patch(t *testing.T, body string) (int, account) {
	t.Helper()
	return f.patchID(t, f.id, body)
}

func (f *patchFixture) patchID(t *testing.T, id, body string) (int, account) {
	t.Helper()
	rec := httptest.NewRecorder()
	f.engine.ServeHTTP(rec, httptest.NewRequest(http.MethodPatch, "/accounts/"+id, strings.NewReader(body)))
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
	if err != nil || !f.targetDisabled(accounts) || f.api.drain.has(f.account) {
		t.Fatalf("after ttl: %+v err=%v draining=%v", accounts, err, f.api.drain.has(f.account))
	}
}

func (f *patchFixture) targetDisabled(accounts []account) bool {
	for _, acc := range accounts {
		if acc.ID == f.id {
			return !acc.Enabled && acc.State == "disabled"
		}
	}
	return false
}

func TestPatchDrainingRefusedWithoutAnotherServingAccount(t *testing.T) {
	for _, c := range []struct {
		name   string
		sizes  []int
		before func(t *testing.T, f *patchFixture)
		want   int
	}{
		{"only account", []int{1}, nil, http.StatusConflict},
		{"other account disabled", []int{2}, func(t *testing.T, f *patchFixture) {
			if code, _ := f.patchID(t, f.others[0].ID, `{"enabled":false}`); code != 200 {
				t.Fatalf("disable other -> %d", code)
			}
		}, http.StatusConflict},
		{"other account draining", []int{2}, func(t *testing.T, f *patchFixture) {
			if code, _ := f.patchID(t, f.others[0].ID, `{"draining":true}`); code != 200 {
				t.Fatalf("drain other -> %d", code)
			}
		}, http.StatusConflict},
		{"other account in another group", []int{1, 1}, nil, http.StatusConflict},
		{"other account serving", []int{2}, nil, http.StatusOK},
	} {
		t.Run(c.name, func(t *testing.T) {
			f := newPatchFixtureGroups(t, c.sizes...)
			if c.before != nil {
				c.before(t, f)
			}
			code, _ := f.patch(t, `{"draining":true}`)
			if code != c.want || f.api.drain.has(f.account) != (c.want == http.StatusOK) {
				t.Fatalf("PATCH draining:true -> %d, drain.has=%v, want %d", code, f.api.drain.has(f.account), c.want)
			}
		})
	}
}

func TestPatchDrainingRefusedWhenOtherAccountNeedsReauth(t *testing.T) {
	f := newPatchFixture(t)
	other := f.others[0]
	if err := f.db.Model(&models.Credential{}).Where("id = ?", other.credentialID).
		Update("auth_state", models.CredentialAuthStateReauthorizationRequired).Error; err != nil {
		t.Fatal(err)
	}
	f.registry.SetCredentialAuthState(other.credentialID, state.CredentialAuthStateReauthorizationRequired)
	accounts, err := f.api.list(t.Context())
	if err != nil {
		t.Fatal(err)
	}
	for _, acc := range accounts {
		if acc.ID == other.ID && acc.State != "reauth_required" {
			t.Fatalf("fixture: other state = %q, want reauth_required", acc.State)
		}
	}
	if code, _ := f.patch(t, `{"draining":true}`); code != http.StatusConflict || f.api.drain.has(f.account) {
		t.Fatalf("draining beside a reauth_required account -> %d, drain.has=%v, want 409", code, f.api.drain.has(f.account))
	}
}

func TestConcurrentDrainPatchesOfLastTwoAccountsAdmitExactlyOne(t *testing.T) {
	f := newPatchFixture(t)
	ids := []string{f.id, f.others[0].ID}
	// The check-then-set window is narrow: one fixture is hammered, since without patchMu both PATCHes win within a few rounds.
	for round := 0; round < 300; round++ {
		codes := make([]int, 2)
		start := make(chan struct{})
		var wg sync.WaitGroup
		for i := range ids {
			wg.Add(1)
			go func() {
				defer wg.Done()
				<-start
				codes[i], _ = f.patchID(t, ids[i], `{"draining":true}`)
			}()
		}
		close(start)
		wg.Wait()
		ok, conflict := 0, 0
		for _, c := range codes {
			switch c {
			case http.StatusOK:
				ok++
			case http.StatusConflict:
				conflict++
			}
		}
		if ok != 1 || conflict != 1 || len(f.api.drain.entries) != 1 {
			t.Fatalf("round %d: codes=%v entries=%d, want one 200 and one 409", round, codes, len(f.api.drain.entries))
		}
		for _, id := range ids {
			if code, _ := f.patchID(t, id, `{"draining":false}`); code != http.StatusOK {
				t.Fatalf("round %d: reset %s -> %d", round, id, code)
			}
		}
	}
}
