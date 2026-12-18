package config

import "testing"

func TestAgentRuntimeEngines(t *testing.T) {
	for _, engine := range []string{"", "pi", "rust"} {
		if err := (AgentRuntimeConfig{Engine: engine}).Validate(); err != nil {
			t.Fatalf("engine %q rejected: %v", engine, err)
		}
	}
	if (AgentRuntimeConfig{Engine: "eino"}).Validate() == nil {
		t.Fatal("unsupported engine accepted")
	}
}
