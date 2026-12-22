mock_provider "aws" {
  mock_data "aws_ami" {
    defaults = {
      id = "ami-00000000000000000"
    }
  }
  mock_data "aws_iam_policy_document" {
    defaults = {
      json = "{\"Version\":\"2012-10-17\",\"Statement\":[]}"
    }
  }
}

variables {
  region                 = "us-east-2"
  geyser_url             = "https://example.invalid:443"
  geyser_x_token         = "token"
  grafana_admin_password = "a-strong-password-for-tests"
  telegram_bot_token     = "000000:test"
  telegram_chat_id       = "-100000"
}

run "renders_a_program_upgrade_alert" {
  command = apply

  variables {
    program_id = "De1egAFMkMWZSN5rYXRj9CAdheBamobVNubTsi9avR44"
    alerts = [
      { kind = "program_upgrade", name = "program_upgraded", severity = "critical", channels = ["telegram"], label_fields = ["authority", "new_authority"] },
    ]
  }

  assert {
    condition     = strcontains(local.microscope_config, "kind = \"program_upgrade\"\nname = \"program_upgraded\"\n")
    error_message = "a program_upgrade alert renders its kind and action"
  }
}

run "rejects_an_unknown_alert_kind" {
  command = plan

  variables {
    program_id = "De1egAFMkMWZSN5rYXRj9CAdheBamobVNubTsi9avR44"
    alerts = [
      { kind = "loader", name = "program_upgraded", severity = "critical" },
    ]
  }

  expect_failures = [var.alerts]
}

run "rejects_a_program_upgrade_name_the_indexer_never_emits" {
  command = plan

  variables {
    program_id = "De1egAFMkMWZSN5rYXRj9CAdheBamobVNubTsi9avR44"
    alerts = [
      { kind = "program_upgrade", name = "upgrade", severity = "critical" },
    ]
  }

  expect_failures = [var.alerts]
}

run "rejects_a_failed_condition_on_a_program_upgrade_alert" {
  command = plan

  variables {
    program_id = "De1egAFMkMWZSN5rYXRj9CAdheBamobVNubTsi9avR44"
    alerts = [
      { kind = "program_upgrade", name = "program_closed", severity = "critical", conditions = [{ field = "failed", operator = "eq", value = true }] },
    ]
  }

  expect_failures = [var.alerts]
}

run "rejects_a_failed_condition_on_a_multisig_alert" {
  command = plan

  variables {
    program_id = "De1egAFMkMWZSN5rYXRj9CAdheBamobVNubTsi9avR44"
    alerts = [
      { kind = "multisig", name = "proposal_approved", severity = "critical", conditions = [{ field = "failed", operator = "eq", value = false }] },
    ]
  }

  expect_failures = [var.alerts]
}

run "keeps_other_conditions_on_a_program_upgrade_alert" {
  command = plan

  variables {
    program_id = "De1egAFMkMWZSN5rYXRj9CAdheBamobVNubTsi9avR44"
    alerts = [
      { kind = "program_upgrade", name = "upgrade_authority_changed", severity = "critical", conditions = [{ field = "new_authority", operator = "exists" }] },
    ]
  }
}
