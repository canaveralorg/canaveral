package main

import (
	"bytes"
	"image"
	"image/png"
	"io"
	"math"
	"net"
	"net/http"
	"net/http/httptest"
	"regexp"
	"testing"
)

func TestParseMode(t *testing.T) {
	for _, test := range []struct {
		args []string
		want string
	}{
		{nil, "web"},
		{[]string{"web"}, "web"},
		{[]string{"render"}, "render"},
		{[]string{"serve"}, ""},
		{[]string{"web", "render"}, ""},
	} {
		got, err := parseMode(test.args)
		if got != test.want || (err != nil) != (test.want == "") {
			t.Errorf("parseMode(%q) = %q, %v", test.args, got, err)
		}
	}
}

func TestParseTile(t *testing.T) {
	for query, want := range map[string]tileRequest{
		"x=0&y=0&seed=0":          {0, 0, 0},
		"x=7&y=3&seed=9999":       {7, 3, 9999},
		"seed=42&y=1&x=2&cache=1": {2, 1, 42},
	} {
		if got, err := parseTile(query); err != nil || got != want {
			t.Errorf("parseTile(%q) = %v, %v", query, got, err)
		}
	}
	for _, query := range []string{
		"", "x=0&y=0", "x=8&y=0&seed=0", "x=0&y=4&seed=0", "x=0&y=0&seed=10000",
		"x=-1&y=0&seed=0", "x=%2B1&y=0&seed=0", "x=1.5&y=0&seed=0", "x=&y=0&seed=0",
		"x=0&x=1&y=0&seed=0", "x=0&y=0&seed=00001", "x=0&y=0&seed=%zz",
	} {
		if _, err := parseTile(query); err == nil {
			t.Errorf("parseTile(%q) accepted", query)
		}
	}
}

func TestTilesAreRepeatableAndSeeded(t *testing.T) {
	first := renderTile(tileRequest{3, 1, 7})
	if first.Bounds() != image.Rect(0, 0, tileSize, tileSize) {
		t.Fatalf("bounds %v", first.Bounds())
	}
	if !bytes.Equal(first.Pix, renderTile(tileRequest{3, 1, 7}).Pix) {
		t.Error("same request rendered differently")
	}
	if bytes.Equal(first.Pix, renderTile(tileRequest{3, 1, 8}).Pix) {
		t.Error("seed has no effect")
	}
}

func TestTilesHaveTexture(t *testing.T) {
	for _, tile := range []tileRequest{{0, 0, 0}, {7, 3, 1}, {3, 1, 42}, {4, 2, 1234}, {1, 3, 9999}} {
		rendered := renderTile(tile)
		colors := map[[3]uint8]bool{}
		var sum, squares float64
		for i := 0; i < len(rendered.Pix); i += 4 {
			r, g, b := rendered.Pix[i], rendered.Pix[i+1], rendered.Pix[i+2]
			colors[[3]uint8{r, g, b}] = true
			luma := 0.299*float64(r) + 0.587*float64(g) + 0.114*float64(b)
			sum += luma
			squares += luma * luma
		}
		pixels := float64(tileSize * tileSize)
		deviation := math.Sqrt(squares/pixels - (sum/pixels)*(sum/pixels))
		if len(colors) < 2000 || deviation < 15 {
			t.Errorf("%v is flat: %d colors, luma deviation %.1f", tile, len(colors), deviation)
		}
	}
}

func TestNeighboringTilesJoin(t *testing.T) {
	left, right := renderTile(tileRequest{2, 1, 5}), renderTile(tileRequest{3, 1, 5})
	difference := func(a *image.RGBA, ax int, b *image.RGBA, bx int) (total float64) {
		for y := 0; y < tileSize; y++ {
			i, j := a.PixOffset(ax, y), b.PixOffset(bx, y)
			for c := 0; c < 3; c++ {
				total += math.Abs(float64(a.Pix[i+c]) - float64(b.Pix[j+c]))
			}
		}
		return total
	}
	seam := difference(left, tileSize-1, right, 0)
	inside := (difference(left, tileSize-2, left, tileSize-1) + difference(right, 0, right, 1)) / 2
	if seam > 2*inside {
		t.Errorf("visible seam: %.0f across, %.0f inside", seam, inside)
	}
}

func get(t *testing.T, url string) (*http.Response, []byte) {
	t.Helper()
	response, err := http.Get(url)
	if err != nil {
		t.Fatal(err)
	}
	defer response.Body.Close()
	body, err := io.ReadAll(response.Body)
	if err != nil {
		t.Fatal(err)
	}
	return response, body
}

func TestWebProxiesToSidecar(t *testing.T) {
	sidecar := httptest.NewServer(newRenderHandler("deadbeef"))
	defer sidecar.Close()
	web := httptest.NewServer(newWebHandler(sidecar.URL, newSidecarClient()))
	defer web.Close()

	response, body := get(t, web.URL+"/tile?x=1&y=2&seed=3")
	if response.StatusCode != http.StatusOK || response.Header.Get("Content-Type") != "image/png" {
		t.Fatalf("tile: %s %q", response.Status, response.Header.Get("Content-Type"))
	}
	decoded, err := png.Decode(bytes.NewReader(body))
	if err != nil || decoded.Bounds() != image.Rect(0, 0, tileSize, tileSize) {
		t.Fatalf("tile is not a %dpx PNG: %v", tileSize, err)
	}
	identity := func(response *http.Response) {
		t.Helper()
		if worker := response.Header.Get("X-Worker"); worker != "127.0.0.1" {
			t.Errorf("X-Worker = %q", worker)
		}
		if id := response.Header.Get("X-Sidecar"); id != "deadbeef" {
			t.Errorf("X-Sidecar = %q", id)
		}
	}
	identity(response)

	response, _ = get(t, web.URL+"/health")
	if response.StatusCode != http.StatusOK {
		t.Fatalf("health: %s", response.Status)
	}
	identity(response)

	sidecar.Close()
	for _, path := range []string{"/health", "/tile?x=1&y=2&seed=3"} {
		response, _ = get(t, web.URL+path)
		if response.StatusCode != http.StatusBadGateway || response.Header.Get("X-Sidecar") != "" {
			t.Errorf("%s without sidecar: %s", path, response.Status)
		}
	}
}

func TestWebRoutes(t *testing.T) {
	// Nothing here may reach the sidecar.
	web := httptest.NewServer(newWebHandler("http://127.0.0.1:0", newSidecarClient()))
	defer web.Close()
	for path, status := range map[string]int{
		"/":                    http.StatusOK,
		"/missing":             http.StatusNotFound,
		"/tile?x=9&y=0&seed=1": http.StatusBadRequest,
	} {
		if response, _ := get(t, web.URL+path); response.StatusCode != status {
			t.Errorf("GET %s: %s", path, response.Status)
		}
	}
	if _, body := get(t, web.URL+"/"); !bytes.Equal(body, index) || len(index) == 0 {
		t.Error("index.html not served")
	}
	response, err := http.Post(web.URL+"/tile?x=0&y=0&seed=0", "text/plain", nil)
	if err != nil {
		t.Fatal(err)
	}
	response.Body.Close()
	if response.StatusCode != http.StatusMethodNotAllowed {
		t.Errorf("POST: %s", response.Status)
	}
}

func TestSidecarIdentity(t *testing.T) {
	first, err := processID()
	if err != nil || !regexp.MustCompile(`^[0-9a-f]{8}$`).MatchString(first) {
		t.Fatalf("processID = %q, %v", first, err)
	}
}

func TestWebClosesEveryConnection(t *testing.T) {
	listener, err := net.Listen("tcp4", "127.0.0.1:0")
	if err != nil {
		t.Fatal(err)
	}
	server := newServer(newWebHandler("http://127.0.0.1:0", newSidecarClient()), false)
	go server.Serve(listener)
	defer server.Close()
	if response, _ := get(t, "http://"+listener.Addr().String()+"/"); !response.Close {
		t.Error("web kept the connection open")
	}
}
