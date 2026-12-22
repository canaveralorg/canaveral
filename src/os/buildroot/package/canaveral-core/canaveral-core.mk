################################################################################
#
# canaveral-core
#
################################################################################

# A published release: the archive is checked against canaveral-core.hash,
# copied from the release's SHA256SUMS.
CANAVERAL_CORE_VERSION = 0.10.0-rc.1
ifeq ($(BR2_aarch64),y)
CANAVERAL_CORE_ARCH = arm64
else
CANAVERAL_CORE_ARCH = x86_64
endif
CANAVERAL_CORE_SOURCE = canaveral-$(CANAVERAL_CORE_VERSION)-linux-$(CANAVERAL_CORE_ARCH).tar.gz
CANAVERAL_CORE_SITE = https://github.com/seventwo-studio/canaveral/releases/download/v$(CANAVERAL_CORE_VERSION)
CANAVERAL_CORE_LICENSE = MIT
CANAVERAL_CORE_LICENSE_FILES = LICENSE THIRD_PARTY_LICENSES.txt

define CANAVERAL_CORE_USERS
	canaveral-core -1 canaveral-core -1 * /var/lib/canaveral-core - - Canaveral Core
endef

define CANAVERAL_CORE_INSTALL_TARGET_CMDS
	$(INSTALL) -D -m 0755 $(@D)/canaverald $(TARGET_DIR)/usr/lib/canaveral-core/canaverald
	$(INSTALL) -D -m 0755 $(@D)/canaveral $(TARGET_DIR)/usr/lib/canaveral-core/canaveral
	ln -sf ../lib/canaveral-core/canaveral $(TARGET_DIR)/usr/bin/canaveral
	$(INSTALL) -D -m 0644 $(CANAVERAL_CORE_PKGDIR)/config.json \
		$(TARGET_DIR)/etc/canaveral-core/config.json
endef

# The unit `canaverald install` writes on other Linux hosts.
CANAVERAL_CORE_UNIT = $(BR2_EXTERNAL_CANAVERAL_OS_PATH)/../../apps/daemon/install/fixtures/canaveral-core.service

define CANAVERAL_CORE_INSTALL_INIT_SYSTEMD
	$(INSTALL) -D -m 0644 $(CANAVERAL_CORE_UNIT) \
		$(TARGET_DIR)/usr/lib/systemd/system/canaveral-core.service
	$(INSTALL) -D -m 0644 $(CANAVERAL_CORE_PKGDIR)/health-core.conf \
		$(TARGET_DIR)/usr/lib/systemd/system/canaveral-health.service.d/core.conf
endef

$(eval $(generic-package))
