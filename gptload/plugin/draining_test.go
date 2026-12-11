package nyra

import (
	"errors"
	"os"
	"path/filepath"
	"testing"
	"time"

	"gpt-load/internal/control"
	"gpt-load/internal/extension"
	"gpt-load/internal/state"
)

func TestBuildAccountDraining(t *testing.T) {
	disabled := item("n", "")
	disabled.ConfiguredStatus = "disabled"
	reauth := item("n", "")
	reauth.AuthState, reauth.AuthErrorCode = string(state.CredentialAuthStateReauthorizationRequired), "refresh_rejected"
	limited := withWindows(item("n", ""), control.ObservationQuotaWindow{Label: "w", Scope: "account", Utilization: fp(1)})
	cases := []struct {
		name     string
		item     control.CredentialItemResponse
		draining bool
		state    string
		enabled  bool
		windows  int
	}{
		{"draining ready", withWindows(item("n", "")), true, "draining", true, 0},
		{"draining keeps windows", limited, true, "draining", true, 1},
		{"draining without observation", item("n", ""), true, "draining", true, 0},
		{"draining over reauth", reauth, true, "reauth_required", true, 0},
		{"disabled beats draining", disabled, true, "disabled", false, 0},
		{"not draining", limited, false, "limited", true, 1},
	}
	for _, c := range cases {
		got := buildAccount("claude", 1, c.item, c.draining)
		if got.State != c.state || got.Enabled != c.enabled || len(got.Windows) != c.windows {
			t.Fatalf("%s: state=%q enabled=%v windows=%d; want %q %v %d", c.name, got.State, got.Enabled, len(got.Windows), c.state, c.enabled, c.windows)
		}
		if want := c.draining && c.state != "disabled"; got.Draining != want {
			t.Fatalf("%s: draining flag = %v, want %v", c.name, got.Draining, want)
		}
	}
}

func TestFilterDraining(t *testing.T) {
	p := &plugin{}
	p.drain.load(filepath.Join(t.TempDir(), drainingFile))
	extension.Register(p)
	now := time.Unix(1000, 0)
	_ = p.drain.set(1, 10, now)
	_ = p.drain.set(2, 10, now)
	ids := map[uint]struct{}{1: {}, 2: {}, 3: {}}
	refs := map[uint]state.CredentialRef{1: {ID: 1}, 2: {ID: 2}, 3: {ID: 3}}
	extension.FilterDraining(ids, refs, 2)
	if _, ok := ids[1]; ok || len(ids) != 2 || len(refs) != 2 {
		t.Fatalf("ids=%v refs=%v", ids, refs)
	}
	if _, ok := ids[2]; !ok {
		t.Fatal("preferred draining credential was removed")
	}
	if !p.drain.entries[2].LastHit.After(now) || !p.drain.entries[1].LastHit.Equal(now) {
		t.Fatalf("affinity hit not noted on preferred only: %v", p.drain.entries)
	}
}

func TestDrainSweep(t *testing.T) {
	path := filepath.Join(t.TempDir(), drainingFile)
	var d drainSet
	d.load(path)
	t0 := time.Unix(1000, 0)
	_ = d.set(1, 10, t0)
	_ = d.set(2, 10, t0)
	_ = d.set(3, 20, t0)
	d.hit(2, t0.Add(50*time.Minute))
	var disabled []uint
	disable := func(group, id uint) error {
		if id == 3 {
			return errors.New("boom")
		}
		disabled = append(disabled, id)
		return nil
	}
	now := t0.Add(90 * time.Minute)
	d.sweep(now, time.Hour, disable)
	if len(disabled) != 1 || disabled[0] != 1 || d.has(1) || !d.has(2) || !d.has(3) {
		t.Fatalf("disabled=%v entries=%v", disabled, d.entries)
	}
	var reloaded drainSet
	reloaded.load(path)
	if len(reloaded.entries) != 2 || !reloaded.has(2) || !reloaded.has(3) {
		t.Fatalf("persisted %v", reloaded.entries)
	}
	if err := reloaded.clear(2); err != nil || reloaded.has(2) {
		t.Fatal("clear failed")
	}
	if matches, _ := filepath.Glob(path + ".*"); len(matches) != 0 {
		t.Fatalf("temp files left: %v", matches)
	}
	if _, err := os.Stat(path); err != nil {
		t.Fatal(err)
	}
}
