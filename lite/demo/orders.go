package main

import (
	"encoding/json"
	"fmt"
	"io"
	"log"
	"net/http"
	"strconv"
	"time"

	pphttp "github.com/pinpoint-apm/pinpoint-go-agent/plugin/http/v2"
	pinpoint "github.com/pinpoint-apm/pinpoint-go-agent/v2"
)

func call(r *http.Request, path string) (int, error) {
	req, err := http.NewRequestWithContext(r.Context(), http.MethodGet, "http://127.0.0.1:"+path, nil)
	if err != nil {
		return 0, err
	}
	client := pphttp.WrapClient(&http.Client{Timeout: time.Second})
	resp, err := client.Do(req)
	if err != nil {
		return 0, err
	}
	defer resp.Body.Close()
	body, err := io.ReadAll(resp.Body)
	if err != nil {
		return 0, err
	}
	if resp.StatusCode != 200 {
		return 0, fmt.Errorf("%s: %s", path, resp.Status)
	}
	return strconv.Atoi(string(body))
}

func order(w http.ResponseWriter, r *http.Request) {
	qty, _ := strconv.Atoi(r.URL.Query().Get("qty"))
	if qty < 1 || qty > 5 {
		http.Error(w, "invalid quantity", 400)
		return
	}
	result := map[string]int{"quantity": qty}
	for _, op := range []struct {
		port int
		name string
	}{{18103, "stock"}, {18104, "price"}, {18105, "shipping"}} {
		value, err := call(r, fmt.Sprintf("%d/%s?qty=%d", op.port, op.name, qty))
		if err != nil {
			http.Error(w, err.Error(), 502)
			return
		}
		result[op.name] = value
	}
	result["total"] = result["price"] + result["shipping"]
	if r.URL.Path == "/checkout" {
		paid, err := call(r, fmt.Sprintf("18106/charge?amount=%d&decline=%t", result["total"], r.URL.Query().Get("decline") == "true"))
		if err != nil {
			w.WriteHeader(502)
		}
		result["paid"] = paid
	}
	json.NewEncoder(w).Encode(result)
}

func main() {
	cfg, err := pinpoint.NewConfig(pinpoint.WithAppName("OrdersGo"), pinpoint.WithServiceName("demo-orders"), pinpoint.WithCollectorHost("127.0.0.1"), pinpoint.WithSamplingCounterRate(1))
	if err != nil {
		log.Fatal(err)
	}
	agent, err := pinpoint.NewAgent(cfg)
	if err != nil {
		log.Fatal(err)
	}
	defer agent.Shutdown()
	defer pinpoint.ShutdownOnSignal(agent)()
	http.HandleFunc("/checkout", pphttp.WrapHandlerFunc(order))
	http.HandleFunc("/quote", pphttp.WrapHandlerFunc(order))
	if err := http.ListenAndServe("127.0.0.1:18102", nil); err != nil {
		panic(err)
	}
}
