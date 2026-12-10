package nyra

import (
	"encoding/json"
	"math/big"
	"strings"

	"github.com/sirupsen/logrus"

	"gpt-load/internal/extension"
	"gpt-load/internal/pricing"
	"gpt-load/internal/protocol"
	"gpt-load/internal/state"
)

type modelEnvelope struct {
	Object  *string           `json:"object,omitempty"`
	Data    []json.RawMessage `json:"data"`
	HasMore *bool             `json:"has_more,omitempty"`
	FirstID *string           `json:"first_id,omitempty"`
	LastID  *string           `json:"last_id,omitempty"`
}

func pricedModelList(deps extension.Deps, value protocol.Protocol, body []byte) (result []byte) {
	defer func() {
		if recovered := recover(); recovered != nil {
			logrus.Errorf("nyra plugin: model list pricing panicked: %v", recovered)
			result = body
		}
	}()
	if value == protocol.Gemini || deps.Prices == nil || deps.Manager == nil {
		return body
	}
	table, snapshot := deps.Prices.Load(), deps.Manager.Current()
	if table == nil || snapshot == nil {
		return body
	}
	var list modelEnvelope
	if err := json.Unmarshal(body, &list); err != nil || list.Data == nil {
		return body
	}
	prices := externalPrices(table, snapshot)
	changed := false
	for index, raw := range list.Data {
		var item struct {
			ID string `json:"id"`
		}
		if json.Unmarshal(raw, &item) != nil {
			continue
		}
		price, ok := prices[item.ID]
		if !ok {
			continue
		}
		trimmed := strings.TrimSuffix(strings.TrimSpace(string(raw)), "}")
		list.Data[index] = json.RawMessage(trimmed + `,"pricing":` + price + "}")
		changed = true
	}
	if !changed {
		return body
	}
	out, err := json.Marshal(list)
	if err != nil {
		return body
	}
	return out
}

func externalPrices(table *pricing.Table, snapshot *state.ConfigSnapshot) map[string]string {
	result := map[string]string{}
	for _, byOperation := range snapshot.ExecutionCandidates {
		for _, byModel := range byOperation {
			for external, targets := range byModel {
				if _, done := result[external]; done {
					continue
				}
				for _, target := range targets {
					group, ok := snapshot.Groups[target.GroupID]
					if !ok {
						continue
					}
					rule, found := table.Lookup(pricing.Identity{ChannelID: string(group.ChannelID), ModelID: target.UpstreamModelID})
					if !found {
						continue
					}
					if encoded, ok := encodePricing(rule.Prices); ok {
						result[external] = encoded
						break
					}
				}
			}
		}
	}
	return result
}

func encodePricing(prices pricing.Prices) (string, bool) {
	if !prices.Input.Set || !prices.Output.Set {
		return "", false
	}
	var out strings.Builder
	out.WriteString(`{"prompt":"` + perToken(prices.Input.NanoUSDPerMillion, 1, 1) + `","completion":"` + perToken(prices.Output.NanoUSDPerMillion, 1, 1) + `"`)
	if prices.CacheRead.Set {
		out.WriteString(`,"input_cache_read":"` + perToken(prices.CacheRead.NanoUSDPerMillion, 1, 1) + `"`)
	}
	if prices.CacheWrite.Set {
		out.WriteString(`,"input_cache_write":"` + perToken(prices.CacheWrite.NanoUSDPerMillion, 1, 1) + `"`)
	}
	// 1h cache writes bill at 2x the input price, so the field exists even when the catalog has no cache_write
	out.WriteString(`,"input_cache_write_1h":"` + perToken(prices.Input.NanoUSDPerMillion, 2, 1) + `"`)
	out.WriteString("}")
	return out.String(), true
}

// nano USD per million tokens divided by 1e15 gives USD per token.
func perToken(nanoPerMillion pricing.NanoUSD, numerator, denominator int64) string {
	value := new(big.Rat).SetFrac(
		new(big.Int).Mul(big.NewInt(int64(nanoPerMillion)), big.NewInt(numerator)),
		new(big.Int).Mul(big.NewInt(denominator), big.NewInt(1_000_000_000_000_000)),
	)
	text := strings.TrimRight(value.FloatString(18), "0")
	return strings.TrimSuffix(text, ".")
}
