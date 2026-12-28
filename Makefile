# PLO5 equity calculator — GNU make + gcc/clang (use build.bat for MSVC)
CC      ?= gcc
# generic x64 by default so binaries run on any CPU; NATIVE=1 tunes for
# (and restricts to) the build machine
CFLAGS  ?= -O3 -std=c11 -Wall -Wextra
ifdef NATIVE
  CFLAGS += -march=native
endif
CFLAGS  += -Isrc
LDLIBS   = -lm

ifeq ($(OS),Windows_NT)
  EXE = .exe
else
  EXE =
  CFLAGS += -pthread
  LDLIBS += -pthread
endif

all: plo5calc$(EXE) plo5tests$(EXE) plo5spr$(EXE) plo5setup$(EXE)

plo5calc$(EXE): src/main.c src/plo5.c src/plo5.h
	$(CC) $(CFLAGS) -o $@ src/main.c src/plo5.c $(LDLIBS)

plo5tests$(EXE): tests/tests.c src/plo5.c src/plo5.h src/spr.c src/spr.h
	$(CC) $(CFLAGS) -o $@ tests/tests.c src/plo5.c src/spr.c $(LDLIBS)

plo5spr$(EXE): src/sprcli.c src/spr.c src/spr.h src/plo5.c src/plo5.h
	$(CC) $(CFLAGS) -o $@ src/sprcli.c src/spr.c src/plo5.c $(LDLIBS)

# the manifest stops Windows' installer heuristic (name contains "setup")
# from demanding elevation
ifeq ($(OS),Windows_NT)
plo5setup$(EXE): src/setup.c src/plo5.c src/plo5.h src/plo5setup.rc assets/plo5setup.manifest
	windres src/plo5setup.rc -O coff -o plo5setup_res.o
	$(CC) $(CFLAGS) -o $@ src/setup.c src/plo5.c plo5setup_res.o $(LDLIBS)
else
plo5setup$(EXE): src/setup.c src/plo5.c src/plo5.h
	$(CC) $(CFLAGS) -o $@ src/setup.c src/plo5.c $(LDLIBS)
endif

# Windows-only GUI + quiz (gcc/MinGW): make gui
gui: plo5gui$(EXE) plo5quiz$(EXE)
plo5gui$(EXE): src/gui.c src/plo5.c src/plo5.h src/plo5gui.rc assets/plo5.ico
	windres src/plo5gui.rc -O coff -o plo5gui_res.o
	$(CC) $(CFLAGS) -mwindows -o $@ src/gui.c src/plo5.c plo5gui_res.o -lgdi32 $(LDLIBS)
plo5quiz$(EXE): src/quiz.c src/plo5.c src/plo5.h src/plo5quiz.rc assets/plo5.ico
	windres src/plo5quiz.rc -O coff -o plo5quiz_res.o
	$(CC) $(CFLAGS) -mwindows -o $@ src/quiz.c src/plo5.c plo5quiz_res.o -lgdi32 $(LDLIBS)

# Windows-only web UI server (gcc/MinGW): make web
web: plo5web$(EXE)
plo5web$(EXE): src/web.c src/api.c src/api.h src/plo5.c src/plo5.h src/spr.c src/spr.h src/cfg.c src/cfg.h
	$(CC) $(CFLAGS) -o $@ src/web.c src/api.c src/spr.c src/cfg.c src/plo5.c -lws2_32 $(LDLIBS)

test: plo5tests$(EXE)
	./plo5tests$(EXE)

# the R package carries copies of the engine's sources
RCOPY = plo5.c plo5.h spr.c spr.h
sync-r:
	for f in $(RCOPY); do cp src/$$f rplo5/src/$$f; done
check-r:
	@for f in $(RCOPY); do cmp src/$$f rplo5/src/$$f || { echo "rplo5/src/$$f is out of date: run 'make sync-r'"; exit 1; }; done

bench: plo5calc$(EXE)
	./plo5calc$(EXE) --bench

clean:
	rm -f plo5calc$(EXE) plo5tests$(EXE) plo5gui$(EXE) plo5quiz$(EXE) plo5spr$(EXE) plo5setup$(EXE) plo5web$(EXE) *.o *.obj

.PHONY: all gui web test bench sync-r check-r clean
