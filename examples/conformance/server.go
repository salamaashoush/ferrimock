// An order API in Go, keeping its state in memory.
//
//	go run server.go 8080
//	BUG=race go run server.go 8080
//
// BUG plants one mistake: race, ship-unpaid.
package main

import (
	"encoding/json"
	"fmt"
	"net/http"
	"os"
	"strconv"
	"sync"
	"time"
)

type order struct {
	mu         sync.Mutex
	ID         string  `json:"id"`
	Status     string  `json:"status"`
	Total      float64 `json:"total"`
	AmountPaid float64 `json:"amount_paid"`
}

var (
	bug    = os.Getenv("BUG")
	mu     sync.RWMutex
	orders = map[string]*order{}
	next   int
	moves  = map[[2]string]string{
		{"draft", "pay"}: "paid", {"draft", "cancel"}: "cancelled",
		{"paid", "ship"}: "shipped", {"paid", "refund"}: "refunded",
		{"shipped", "deliver"}: "delivered",
	}
)

func reply(w http.ResponseWriter, status int, body any) {
	w.Header().Set("content-type", "application/json")
	w.WriteHeader(status)
	_ = json.NewEncoder(w).Encode(body)
}

func fail(w http.ResponseWriter, status int, why string) {
	reply(w, status, map[string]string{"error": why})
}

func find(w http.ResponseWriter, r *http.Request) *order {
	mu.RLock()
	defer mu.RUnlock()
	o := orders[r.PathValue("id")]
	if o == nil {
		fail(w, 404, "no such order")
	}
	return o
}

func fire(w http.ResponseWriter, r *http.Request) {
	var body struct{ Amount float64 }
	_ = json.NewDecoder(r.Body).Decode(&body)
	o, event := find(w, r), r.PathValue("event")
	if o == nil {
		return
	}
	if bug != "race" {
		o.mu.Lock()
		defer o.mu.Unlock()
	}
	target := moves[[2]string{o.Status, event}]
	switch {
	case event == "pay" && body.Amount <= 0:
		fail(w, 422, "amount has to be positive")
		return
	case target == "":
		fail(w, 409, "cannot "+event+" an order that is "+o.Status)
		return
	case event == "refund" && body.Amount > o.AmountPaid:
		fail(w, 422, "more than was paid")
		return
	}
	if bug == "race" {
		time.Sleep(time.Millisecond)
	}
	if event == "pay" {
		o.AmountPaid = body.Amount
	}
	o.Status = target
	reply(w, 200, map[string]string{"status": target})
}

func main() {
	if bug == "ship-unpaid" {
		moves[[2]string{"draft", "ship"}] = "shipped"
	}
	http.HandleFunc("POST /orders", func(w http.ResponseWriter, r *http.Request) {
		var body struct{ Total float64 }
		_ = json.NewDecoder(r.Body).Decode(&body)
		mu.Lock()
		next++
		o := &order{ID: "ord_" + strconv.Itoa(next), Status: "draft", Total: body.Total}
		orders[o.ID] = o
		mu.Unlock()
		reply(w, 201, map[string]any{"id": o.ID, "status": o.Status, "total": o.Total})
	})
	http.HandleFunc("GET /orders/{id}", func(w http.ResponseWriter, r *http.Request) {
		if o := find(w, r); o != nil {
			o.mu.Lock()
			defer o.mu.Unlock()
			reply(w, 200, map[string]any{
				"id": o.ID, "status": o.Status, "total": o.Total, "amount_paid": o.AmountPaid,
			})
		}
	})
	http.HandleFunc("DELETE /orders/{id}", func(w http.ResponseWriter, r *http.Request) {
		mu.Lock()
		delete(orders, r.PathValue("id"))
		mu.Unlock()
		w.WriteHeader(204)
	})
	http.HandleFunc("POST /orders/{id}/{event}", fire)
	port := "8080"
	if len(os.Args) > 1 {
		port = os.Args[1]
	}
	fmt.Println("listening on http://127.0.0.1:" + port)
	panic(http.ListenAndServe("127.0.0.1:"+port, nil))
}
