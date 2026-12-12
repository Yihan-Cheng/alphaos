.DEFAULT_GOAL := all
.PHONY: submission-check submission-dry-run submission-sync
submission-check:
	python3 automation/submission.py check
submission-dry-run:
	python3 automation/submission.py dry-run $(if $(BRANCH),--branch "$(BRANCH)")
submission-sync:
	python3 automation/submission.py push $(if $(BRANCH),--branch "$(BRANCH)")
.PHONY: all build kernel-rv kernel-la prepare-baseline test unit run smoke basic basic-all busybox busybox-all official prepare-tests check handoff
.PHONY: auxiliary-disk
all: build auxiliary-disk
auxiliary-disk:
	python3 automation/make_aux_disk.py
build:
	./automation/build.sh all
kernel-rv:
	./automation/build.sh riscv64
kernel-la:
	./automation/build.sh loongarch64
prepare-baseline:
	python3 automation/prepare_baseline.py
test:
	./automation/test.sh
unit:
	./automation/test.sh unit
run:
	./automation/run.sh $(ARCH)
smoke:
	./automation/test.sh smoke $(or $(ARCH),riscv64)
basic:
	./automation/test.sh basic $(or $(ARCH),riscv64)
basic-all:
	./automation/test.sh basic riscv64
	./automation/test.sh basic loongarch64
busybox:
	./automation/test.sh busybox $(or $(ARCH),riscv64)
busybox-all:
	./automation/test.sh busybox riscv64
	./automation/test.sh busybox loongarch64
lmbench:
	./automation/test.sh lmbench $(or $(ARCH),riscv64)
lmbench-all:
	./automation/test.sh lmbench riscv64
	./automation/test.sh lmbench loongarch64
official:
	./automation/test.sh official
prepare-tests:
	python3 automation/prepare_tests.py
check:
	python3 automation/check_project.py
	python3 automation/update_dashboard.py --check
handoff:
	python3 automation/handoff.py
.PHONY: verify-clean
verify-clean:
	python3 automation/verify_clean.py
.PHONY: check-native
check-native:
	python3 automation/check_native.py
.PHONY: prepare-runtime check-runtime run-plan
prepare-runtime:
	python3 automation/runtime.py prepare $(if $(IMAGE),--image "$(IMAGE)")
check-runtime:
	python3 automation/runtime.py check
run-plan:
	python3 automation/runtime.py plan --arch $(or $(ARCH),riscv64)
.PHONY: accept-boot
accept-boot:
	python3 automation/accept_boot.py
.PHONY: prepare-native
prepare-native:
	python3 automation/prepare_native_tools.py
.PHONY: official-check license-check
official-check:
	python3 automation/official.py --check
license-check:
	python3 automation/audit_licenses.py
.PHONY: validate-runtime
validate-runtime:
	python3 automation/validate_runtime.py --mode $(or $(MODE),all)
.PHONY: dashboard dashboard-check
dashboard:
	python3 automation/update_dashboard.py
dashboard-check:
	python3 automation/update_dashboard.py --check
