package nyra

import (
	"encoding/json"
	"testing"

	"gpt-load/internal/channel"
	"gpt-load/internal/extension"
	"gpt-load/internal/pricing"
	"gpt-load/internal/protocol"
	"gpt-load/internal/state"
)

type fixedPrices struct{ table *pricing.Table }

func (f fixedPrices) Load() *pricing.Table { return f.table }

type panicPrices struct{}

func (panicPrices) Load() *pricing.Table { panic("boom") }

func usd(v int64) pricing.Price {
	return pricing.Price{NanoUSDPerMillion: pricing.NanoUSD(v), Set: true}
}

// Group 1 (openai) maps upstream "up-priced" -> "ext-priced" and "up-bare" -> "ext-bare".
func pricingDeps(t *testing.T, prices pricing.Prices) extension.Deps {
	t.Helper()
	table, err := pricing.NewTable([]pricing.Rule{{Identity: pricing.Identity{ChannelID: "openai", ModelID: "up-priced"}, Prices: prices}})
	if err != nil {
		t.Fatal(err)
	}
	manager := state.NewManager()
	_, err = manager.Publish(state.CompileInput{
		ChannelRegistry: channel.NewRegistry(),
		Groups: []state.GroupConfig{{
			ID: 1, Name: "g", ChannelID: channel.OpenAI, ConnectionType: "api_key", Params: json.RawMessage(`{}`), Enabled: true,
			Models: []state.ModelConfig{{ID: "up-priced", Alias: "ext-priced"}, {ID: "up-bare", Alias: "ext-bare"}},
		}},
	})
	if err != nil {
		t.Fatal(err)
	}
	return extension.Deps{Manager: manager, Prices: fixedPrices{table}}
}

func TestEncodePricingConversionAndKeyOrder(t *testing.T) {
	full := pricing.Prices{Input: usd(3_000_000_000), Output: usd(15_000_000_000), CacheRead: usd(300_000_000), CacheWrite: usd(3_750_000_000)}
	got, ok := encodePricing(full)
	want := `{"prompt":"0.000003","completion":"0.000015","input_cache_read":"0.0000003","input_cache_write":"0.00000375","input_cache_write_1h":"0.000006"}`
	if !ok || got != want {
		t.Fatalf("encodePricing = %s, %v; want %s", got, ok, want)
	}
	// 1h = 2 x prompt, independent of CacheWrite (OpenAI/Gemini have no cache_write).
	noWrite, _ := encodePricing(pricing.Prices{Input: usd(1_000_000_000), Output: usd(2_000_000_000), CacheRead: usd(1)})
	if noWrite != `{"prompt":"0.000001","completion":"0.000002","input_cache_read":"0.000000000000001","input_cache_write_1h":"0.000002"}` {
		t.Fatalf("without cache write = %s", noWrite)
	}
	zero, _ := encodePricing(pricing.Prices{Input: usd(0), Output: usd(0)})
	if zero != `{"prompt":"0","completion":"0","input_cache_write_1h":"0"}` {
		t.Fatalf("explicit zero price = %s", zero)
	}
}

func TestEncodePricingOpenAIStyleWithoutCacheWriteKeepsOneHour(t *testing.T) {
	got, ok := encodePricing(pricing.Prices{Input: usd(2_500_000_000), Output: usd(10_000_000_000), CacheRead: usd(1_250_000_000)})
	want := `{"prompt":"0.0000025","completion":"0.00001","input_cache_read":"0.00000125","input_cache_write_1h":"0.000005"}`
	if !ok || got != want {
		t.Fatalf("encodePricing = %s, %v; want %s", got, ok, want)
	}
}

func TestEncodePricingRequiresInputAndOutput(t *testing.T) {
	for name, p := range map[string]pricing.Prices{
		"empty":       {},
		"input only":  {Input: usd(1)},
		"output only": {Output: usd(1)},
		"cache only":  {CacheRead: usd(1), CacheWrite: usd(1)},
	} {
		if got, ok := encodePricing(p); ok || got != "" {
			t.Fatalf("%s: encodePricing = %q, %v", name, got, ok)
		}
	}
}

func TestPricedModelListAppendsPricingLastAndLeavesUnpricedItemUntouched(t *testing.T) {
	deps := pricingDeps(t, pricing.Prices{Input: usd(3_000_000_000), Output: usd(15_000_000_000), CacheWrite: usd(3_750_000_000)})
	body := []byte(`{"object":"list","data":[{"id":"ext-priced","object":"model","owned_by":"x"},{"id":"ext-bare","object":"model"},{"id":"other","object":"model"}]}`)
	out := pricedModelList(deps, protocol.OpenAICompletions, body)
	want := `{"object":"list","data":[{"id":"ext-priced","object":"model","owned_by":"x","pricing":{"prompt":"0.000003","completion":"0.000015","input_cache_write":"0.00000375","input_cache_write_1h":"0.000006"}},{"id":"ext-bare","object":"model"},{"id":"other","object":"model"}]}`
	if string(out) != want {
		t.Fatalf("out = %s\nwant %s", out, want)
	}
	var parsed struct {
		Data []map[string]json.RawMessage `json:"data"`
	}
	if err := json.Unmarshal(out, &parsed); err != nil {
		t.Fatal(err)
	}
	if _, has := parsed.Data[1]["pricing"]; has {
		t.Fatal("item without a price rule got a pricing object")
	}
}

func TestPricedModelListAnthropicEnvelopeKeepsPaginationFields(t *testing.T) {
	deps := pricingDeps(t, pricing.Prices{Input: usd(1_000_000_000), Output: usd(2_000_000_000)})
	body := []byte(`{"data":[{"id":"ext-priced","type":"model"}],"has_more":false,"first_id":"a","last_id":"b"}`)
	out := pricedModelList(deps, protocol.Anthropic, body)
	want := `{"data":[{"id":"ext-priced","type":"model","pricing":{"prompt":"0.000001","completion":"0.000002","input_cache_write_1h":"0.000002"}}],"has_more":false,"first_id":"a","last_id":"b"}`
	if string(out) != want {
		t.Fatalf("out = %s\nwant %s", out, want)
	}
}

func TestPricedModelListReturnsBodyIntact(t *testing.T) {
	deps := pricingDeps(t, pricing.Prices{Input: usd(1), Output: usd(1)})
	priced := []byte(`{"data":[{"id":"ext-priced"}]}`)
	cases := map[string]struct {
		deps  extension.Deps
		proto protocol.Protocol
		body  []byte
	}{
		"gemini list untouched":   {deps, protocol.Gemini, priced},
		"no price provider":       {extension.Deps{Manager: deps.Manager}, protocol.OpenAICompletions, priced},
		"no manager":              {extension.Deps{Prices: deps.Prices}, protocol.OpenAICompletions, priced},
		"nil table":               {extension.Deps{Manager: deps.Manager, Prices: fixedPrices{}}, protocol.OpenAICompletions, priced},
		"not json":                {deps, protocol.OpenAICompletions, []byte(`nope`)},
		"no data key":             {deps, protocol.OpenAICompletions, []byte(`{"object":"list"}`)},
		"no item matches a price": {deps, protocol.OpenAICompletions, []byte(`{ "data": [ {"id": "other"} ] }`)},
		"panic recovered":         {extension.Deps{Manager: deps.Manager, Prices: panicPrices{}}, protocol.OpenAICompletions, priced},
	}
	for name, c := range cases {
		if got := pricedModelList(c.deps, c.proto, c.body); string(got) != string(c.body) {
			t.Fatalf("%s: body changed to %s", name, got)
		}
	}
}

func TestPricedModelListSkipsRuleWithoutInputOutput(t *testing.T) {
	deps := pricingDeps(t, pricing.Prices{CacheRead: usd(1)})
	body := []byte(`{"data":[{"id":"ext-priced"}]}`)
	if got := pricedModelList(deps, protocol.OpenAICompletions, body); string(got) != string(body) {
		t.Fatalf("body changed to %s", got)
	}
}

func TestPluginModelListUsesDepsFromSetup(t *testing.T) {
	deps := pricingDeps(t, pricing.Prices{Input: usd(1_000_000_000), Output: usd(2_000_000_000)})
	t.Setenv(accessKeyIDsEnv, "")
	p := &plugin{}
	p.Setup(deps)
	out := p.ModelList(protocol.OpenAICompletions, []byte(`{"data":[{"id":"ext-priced"}]}`))
	want := `{"data":[{"id":"ext-priced","pricing":{"prompt":"0.000001","completion":"0.000002","input_cache_write_1h":"0.000002"}}]}`
	if string(out) != want {
		t.Fatalf("out = %s", out)
	}
}
