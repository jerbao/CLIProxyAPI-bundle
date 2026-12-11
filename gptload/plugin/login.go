package nyra

import (
	"encoding/json"
	"net/http"
	"sort"
	"strings"
	"sync"

	"github.com/gin-gonic/gin"

	"gpt-load/internal/channel"
	"gpt-load/internal/connection"
	"gpt-load/internal/control"
)

var familyChannel = map[string]string{"claude": "claude", "codex": "codex", "gemini": "antigravity"}

// shortcut: stage->group lives in memory, a restart drops pending logins; keep if logins stay short (stages expire anyway).
type logins struct {
	mu     sync.Mutex
	groups map[string]uint
}

func (l *logins) put(stageID string, groupID uint) {
	l.mu.Lock()
	defer l.mu.Unlock()
	if l.groups == nil {
		l.groups = map[string]uint{}
	}
	l.groups[stageID] = groupID
}

func (l *logins) get(stageID string) (uint, bool) {
	l.mu.Lock()
	defer l.mu.Unlock()
	id, ok := l.groups[stageID]
	return id, ok
}

func (l *logins) drop(stageID string) {
	l.mu.Lock()
	defer l.mu.Unlock()
	delete(l.groups, stageID)
}

type loginRequest struct {
	Family  string `json:"family"`
	GroupID *uint  `json:"group_id"`
}

type callbackRequest struct {
	CallbackURL string `json:"callback_url"`
}

func (a *api) pickGroup(family string, requested *uint) (uint, bool) {
	channelID, ok := familyChannel[family]
	snapshot := a.deps.Manager.Current()
	if !ok || snapshot == nil {
		return 0, false
	}
	var ids []uint
	for id, group := range snapshot.Groups {
		if group.ConnectionType == connection.Subscription && string(group.ChannelID) == channelID {
			ids = append(ids, id)
		}
	}
	sort.Slice(ids, func(i, j int) bool { return ids[i] < ids[j] })
	for _, id := range ids {
		if requested == nil || *requested == id {
			return id, true
		}
	}
	return 0, false
}

func strictBody(c *gin.Context, into any) bool {
	decoder := json.NewDecoder(c.Request.Body)
	decoder.DisallowUnknownFields()
	if err := decoder.Decode(into); err != nil || decoder.More() {
		c.JSON(http.StatusBadRequest, gin.H{"error": "invalid body"})
		return false
	}
	return true
}

func (a *api) loginStart(c *gin.Context) {
	var request loginRequest
	if !strictBody(c, &request) {
		return
	}
	groupID, ok := a.pickGroup(strings.ToLower(request.Family), request.GroupID)
	if !ok {
		c.JSON(http.StatusNotFound, gin.H{"error": "no subscription group for this family"})
		return
	}
	result, err := a.deps.Service.BeginGroupCredentialAuthorization(c.Request.Context(), groupID, channel.ID(familyChannel[strings.ToLower(request.Family)]))
	if err != nil {
		writeError(c, err)
		return
	}
	a.logins.put(result.StageID, groupID)
	c.Header("Cache-Control", "no-store")
	c.JSON(http.StatusOK, result)
}

// finish attaches a ready stage to its group so the account shows up in /accounts.
func (a *api) finish(c *gin.Context, stageID string, groupID uint, result control.CredentialStageResult) {
	if result.Status == "ready" {
		if _, err := a.deps.Service.ConnectGroupCredentials(c.Request.Context(), groupID, []string{stageID}); err != nil {
			writeError(c, err)
			return
		}
		a.logins.drop(stageID)
		result.Status = "connected"
	}
	c.Header("Cache-Control", "no-store")
	c.JSON(http.StatusOK, result)
}

func (a *api) loginCallback(c *gin.Context) {
	stageID := c.Param("stage")
	groupID, ok := a.logins.get(stageID)
	if !ok {
		c.JSON(http.StatusNotFound, gin.H{"error": "unknown login"})
		return
	}
	var request callbackRequest
	if !strictBody(c, &request) {
		return
	}
	result, err := a.deps.Service.CompleteCredentialAuthorizationCallback(c.Request.Context(), stageID, request.CallbackURL)
	if err != nil {
		writeError(c, err)
		return
	}
	a.finish(c, stageID, groupID, result)
}

func (a *api) loginPoll(c *gin.Context) {
	stageID := c.Param("stage")
	groupID, ok := a.logins.get(stageID)
	if !ok {
		c.JSON(http.StatusNotFound, gin.H{"error": "unknown login"})
		return
	}
	result, err := a.deps.Service.PollCredentialDeviceAuthorization(c.Request.Context(), stageID)
	if err != nil {
		writeError(c, err)
		return
	}
	a.finish(c, stageID, groupID, result)
}

func (a *api) loginCancel(c *gin.Context) {
	stageID := c.Param("stage")
	if _, ok := a.logins.get(stageID); !ok {
		c.JSON(http.StatusNotFound, gin.H{"error": "unknown login"})
		return
	}
	if err := a.deps.Service.CancelCredentialStage(c.Request.Context(), stageID); err != nil {
		writeError(c, err)
		return
	}
	a.logins.drop(stageID)
	c.Status(http.StatusNoContent)
}
