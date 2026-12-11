// Package nyra adds the Hermes usage, account and model-pricing surface to GPT-Load.
package nyra

import (
	"net/http"
	"os"
	"strconv"
	"strings"
	"sync"

	"github.com/gin-gonic/gin"
	"github.com/sirupsen/logrus"

	"gpt-load/internal/extension"
	"gpt-load/internal/platform/httproute"
	"gpt-load/internal/protocol"
)

const (
	accessKeyIDsEnv = "GPTLOAD_PLUGIN_NYRA_ACCESS_KEY_IDS"
	namespace       = "/plugins/nyra"
)

func init() { extension.Register(&plugin{}) }

type plugin struct {
	mu    sync.RWMutex
	deps  extension.Deps
	drain drainSet
}

func (*plugin) Name() string { return "nyra" }

func (p *plugin) ModelList(value protocol.Protocol, body []byte) []byte {
	p.mu.RLock()
	deps := p.deps
	p.mu.RUnlock()
	return pricedModelList(deps, value, body)
}

func (p *plugin) Setup(deps extension.Deps) []httproute.Module {
	p.mu.Lock()
	p.deps = deps
	p.mu.Unlock()
	allowed := parseAccessKeyIDs(os.Getenv(accessKeyIDsEnv))
	if len(allowed) == 0 {
		logrus.Warnf("nyra plugin: %s is empty, routes are not registered", accessKeyIDsEnv)
		return nil
	}
	p.drain.load(dataPath())
	api := &api{deps: deps, drain: &p.drain}
	go api.runSweeper()
	guard := func(handle gin.HandlerFunc) gin.HandlersChain {
		return gin.HandlersChain{func(c *gin.Context) {
			id, ok := deps.AccessKeyID(c)
			if _, listed := allowed[id]; !ok || !listed {
				c.AbortWithStatusJSON(http.StatusForbidden, gin.H{"error": "access key is not allowed"})
				return
			}
			handle(c)
		}}
	}
	routes := []httproute.Route{
		{Name: "nyra.usage", Methods: []string{http.MethodGet}, Path: namespace + "/usage", Handlers: guard(api.usage)},
		{Name: "nyra.usage.refresh", Methods: []string{http.MethodGet}, Path: namespace + "/usage/refresh", Handlers: guard(api.usageRefresh)},
		{Name: "nyra.accounts", Methods: []string{http.MethodGet}, Path: namespace + "/accounts", Handlers: guard(api.accounts)},
		{Name: "nyra.accounts.update", Methods: []string{http.MethodPatch}, Path: namespace + "/accounts/:id", Handlers: guard(api.updateAccount)},
		{Name: "nyra.login.start", Methods: []string{http.MethodPost}, Path: namespace + "/accounts/login", Handlers: guard(api.loginStart)},
		{Name: "nyra.login.callback", Methods: []string{http.MethodPost}, Path: namespace + "/accounts/login/:stage/callback", Handlers: guard(api.loginCallback)},
		{Name: "nyra.login.poll", Methods: []string{http.MethodPost}, Path: namespace + "/accounts/login/:stage/poll", Handlers: guard(api.loginPoll)},
		{Name: "nyra.login.cancel", Methods: []string{http.MethodDelete}, Path: namespace + "/accounts/login/:stage", Handlers: guard(api.loginCancel)},
	}
	return []httproute.Module{deps.Module("nyra", namespace, routes)}
}

func parseAccessKeyIDs(raw string) map[uint]struct{} {
	ids := map[uint]struct{}{}
	for _, part := range strings.Split(raw, ",") {
		if id, err := strconv.ParseUint(strings.TrimSpace(part), 10, 32); err == nil && id > 0 {
			ids[uint(id)] = struct{}{}
		}
	}
	return ids
}
