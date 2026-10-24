.DEFAULT_GOAL := all
.PHONY: all build test run smoke official sync prepare-tests check handoff
all: build
build:
	./automation/build.sh
test:
	./automation/test.sh
run:
	./automation/run.sh
smoke:
	./automation/test.sh smoke
official:
	./automation/test.sh official
sync:
	python3 automation/sync_submission.py
prepare-tests:
	python3 automation/prepare_tests.py
check:
	python3 automation/check_project.py
handoff:
	python3 automation/handoff.py
