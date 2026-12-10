use super::*;

fn record_and_checkpoint_receipt(
    job: &mut Job,
    transaction: DispatchInFlight,
    receipt: ActionReceiptSummary,
    now_epoch_ms: u64,
) -> Result<Sha256Digest, JobError> {
    let receipt_digest = receipt
        .receipt_digest()
        .map_err(|e| JobError::Core(e.to_string()))?;
    let receipt_body = receipt
        .to_canonical_bytes()
        .map_err(|e| JobError::Core(e.to_string()))?;
    let receipt_event_sequence = job.next_sequence();
    let completed = record_receipt_with_facts(
        &mut job.journal,
        transaction,
        receipt_digest,
        vec![
            ("receiptBodyHex".into(), encode_hex(&receipt_body)),
            (
                "receiptEventSequence".into(),
                receipt_event_sequence.to_string(),
            ),
        ],
        now_epoch_ms,
    )
    .map_err(JobError::from_step)?;
    job.move_to(JobState::ReceiptDurable)?;
    let receipt_record = completed.receipt_record_digest();
    let checkpoint_digest =
        checkpoint(&mut job.journal, completed, now_epoch_ms).map_err(JobError::from_step)?;
    job.move_to(JobState::Checkpointed)?;
    job.publish(
        JobEventKind::ActionReceipt,
        now_epoch_ms,
        receipt_record,
        |event| event.receipt = Some(receipt),
    );
    job.publish(
        JobEventKind::StepCheckpointed,
        now_epoch_ms,
        checkpoint_digest,
        |_| {},
    );
    Ok(checkpoint_digest)
}

fn classify_and_stop(
    job: &mut Job,
    step_id: &str,
    now_epoch_ms: u64,
    next_state: JobState,
    stop: JobStop,
    journal_facts: Vec<(OpaqueId, String)>,
    event_facts: Vec<(&str, String)>,
) -> Result<(), JobError> {
    let event_sequence = job.next_sequence();
    let mut facts = journal_facts;
    facts.push((id("eventSequence")?, event_sequence.to_string()));
    let digest = job.journal.append(
        JournalRecordKind::OutcomeClassified,
        now_epoch_ms,
        1,
        id(step_id)?,
        facts,
    )?;
    job.move_to(next_state)?;
    job.stopped = Some(stop);
    job.publish(
        JobEventKind::OutcomeClassified,
        now_epoch_ms,
        digest,
        |event| {
            for (key, value) in event_facts {
                event.facts.push(KeyValue {
                    key: key.to_owned(),
                    value,
                });
            }
        },
    );
    Ok(())
}

impl JobRegistry {
    /// Records what the dispatcher observed and advances the job.
    /// An `OutcomeUnknown` disposition stops the job without replay.
    pub fn complete_dispatch(
        &mut self,
        job_id: &str,
        outcome: DispatchOutcome,
        envelope: &FlashPlanEnvelope,
        _private_plan: &StoredProviderPlan,
        now_epoch_ms: u64,
    ) -> Result<(), JobError> {
        let job = self.jobs.get_mut(job_id).ok_or(JobError::UnknownJob)?;
        let Some(InFlightDispatch { work, transaction }) = job.in_flight.take() else {
            return Err(JobError::NoDispatchInFlight);
        };
        let step_id = work.step_id.clone();

        if let Err(error) = record_transport_evidence(
            &mut job.journal,
            &transaction,
            now_epoch_ms,
            outcome.facts.clone(),
        ) {
            job.in_flight = Some(InFlightDispatch { work, transaction });
            return Err(JobError::from_step(error));
        }

        if outcome.disposition == ActionDisposition::OutcomeUnknown {
            let mut event_facts = vec![("outcome", outcome.disposition.as_str().to_owned())];
            for (k, v) in &outcome.facts {
                event_facts.push((k.as_str(), v.clone()));
            }
            let res = classify_and_stop(
                job,
                &step_id,
                now_epoch_ms,
                JobState::OutcomeUnknown,
                JobStop::DispatchOutcomeUnknown {
                    step_id: step_id.clone(),
                    disposition: outcome.disposition,
                },
                vec![(id("outcome")?, outcome.disposition.as_str().to_owned())],
                event_facts,
            );
            if let Err(error) = res {
                job.in_flight = Some(InFlightDispatch { work, transaction });
                return Err(error);
            }
            return Ok(());
        }

        let mut receipt = ActionReceiptSummary {
            job_id: transaction.job_id().to_owned(),
            plan_id: transaction.plan_id().to_owned(),
            step_id: step_id.clone(),
            action_id: work
                .actions
                .last()
                .map(|action| action.action_id.to_string())
                .unwrap_or_default(),
            attempt_id: transaction.attempt_id().to_owned(),
            permit_id: transaction.permit_id().to_owned(),
            disposition: outcome.disposition.as_str().to_owned(),
            evidence_sha256: outcome.evidence_digest.as_bytes().to_vec(),
            facts: outcome
                .facts
                .iter()
                .map(|(k, v)| KeyValue {
                    key: k.clone(),
                    value: v.clone(),
                })
                .collect(),
            ..ActionReceiptSummary::default()
        };
        match &outcome.verification {
            Some(VerificationOutcome::Verified { strength, range }) => {
                receipt.verification_outcome = "verified".into();
                receipt.verification_strength = strength.as_str().to_owned();
                receipt.verified_range_start = range.start;
                receipt.verified_range_length = range.length;
            }
            Some(VerificationOutcome::TypedSkip { range, reason, .. }) => {
                receipt.verification_outcome = "typedSkip".into();
                receipt.verified_range_start = range.start;
                receipt.verified_range_length = range.length;
                receipt.typed_skip_reason = reason.as_str().to_owned();
            }
            Some(VerificationOutcome::Failed {
                range,
                classification,
            }) => {
                receipt.verification_outcome = "failed".into();
                receipt.verified_range_start = range.start;
                receipt.verified_range_length = range.length;
                receipt.failure_classification = classification.as_str().to_owned();
            }
            None => {}
        }

        let checkpoint = record_and_checkpoint_receipt(job, transaction, receipt, now_epoch_ms)?;

        if matches!(
            outcome.disposition,
            ActionDisposition::ConfirmedNoEffect | ActionDisposition::ConfirmedPartialEffect
        ) {
            let reason = match outcome.disposition {
                ActionDisposition::ConfirmedNoEffect => {
                    format!("{step_id} conclusively failed before taking effect")
                }
                ActionDisposition::ConfirmedPartialEffect => {
                    format!("{step_id} conclusively failed after taking a partial effect")
                }
                _ => unreachable!(),
            };
            let disp = outcome.disposition.as_str().to_owned();
            return classify_and_stop(
                job,
                &step_id,
                now_epoch_ms,
                JobState::ConfirmedFailed,
                JobStop::ConfirmedFailure {
                    reason: reason.clone(),
                },
                vec![
                    (id("outcome")?, "confirmedFailed".into()),
                    (id("actionDisposition")?, disp.clone()),
                    (id("reason")?, reason.clone()),
                ],
                vec![
                    ("outcome", "confirmedFailed".into()),
                    ("actionDisposition", disp),
                    ("reason", reason),
                ],
            );
        }

        if let Some(VerificationOutcome::Failed { classification, .. }) = &outcome.verification {
            let reason = format!(
                "{step_id} verification failed conclusively: {}",
                classification.as_str()
            );
            let cls = classification.as_str().to_owned();
            return classify_and_stop(
                job,
                &step_id,
                now_epoch_ms,
                JobState::ConfirmedFailed,
                JobStop::ConfirmedFailure {
                    reason: reason.clone(),
                },
                vec![
                    (id("outcome")?, "confirmedFailed".into()),
                    (id("reason")?, reason.clone()),
                    (id("failureClassification")?, cls.clone()),
                ],
                vec![
                    ("outcome", "confirmedFailed".into()),
                    ("reason", reason),
                    ("failureClassification", cls),
                ],
            );
        }

        if job.cancellation_requested {
            finish_queued_cancellation(job, now_epoch_ms, checkpoint)
        } else {
            advance(job, envelope, now_epoch_ms, checkpoint)
        }
    }

    /// Records what the authority's own control channel observed.
    pub fn submit_control_receipt(
        &mut self,
        request: &SubmitManagedControlReceiptRequest,
        envelope: &FlashPlanEnvelope,
        _private_plan: &StoredProviderPlan,
        now_epoch_ms: u64,
    ) -> Result<(), JobError> {
        validate_receipt_fact_keys(&request.facts)?;
        let forbidden = request.forbidden_facts();
        if !forbidden.is_empty() {
            return Err(JobError::ReceiptCarriesForbiddenFacts(
                forbidden.into_iter().map(str::to_string).collect(),
            ));
        }

        let job = self
            .jobs
            .get_mut(&request.job_id)
            .ok_or(JobError::UnknownJob)?;
        let (expected, asked) = match job.pending.as_ref() {
            Some(Pending::Control {
                request_id,
                request,
                ..
            }) => (request_id.clone(), request.clone()),
            _ => return Err(JobError::NoControlPending),
        };
        if expected != request.request_id {
            return Err(JobError::WrongRequest {
                expected,
                found: request.request_id.clone(),
            });
        }
        if asked.action != request.action {
            return Err(JobError::WrongControlAction {
                expected: asked.action,
                found: request.action,
            });
        }
        if request.accepted && now_epoch_ms > asked.deadline_epoch_ms {
            return Err(JobError::SnapshotExpired);
        }
        if request.accepted {
            let missing = missing_expected_control_facts(&asked.expected_facts, &request.facts);
            if !missing.is_empty() {
                return Err(JobError::ControlFactsIncomplete(missing));
            }
        }

        let evidence = if request.accepted {
            let evidence = digest_from(&request.evidence_sha256).ok_or(JobError::TagNotADigest)?;
            if canonical_facts_digest(&request.facts) != evidence {
                return Err(JobError::ControlEvidenceMismatch);
            }
            Some(evidence)
        } else {
            None
        };

        let Some(Pending::Control { transaction, .. }) = job.pending.take() else {
            unreachable!()
        };
        let step_id = asked.step_id.clone();
        if let Err(error) = record_transport_evidence(
            &mut job.journal,
            &transaction,
            now_epoch_ms,
            request
                .facts
                .iter()
                .map(|f| (f.key.clone(), f.value.clone()))
                .collect(),
        ) {
            job.pending = Some(Pending::Control {
                request_id: expected,
                request: asked,
                transaction,
            });
            return Err(JobError::from_step(error));
        }

        if !request.accepted {
            let res = classify_and_stop(
                job,
                &step_id,
                now_epoch_ms,
                JobState::OutcomeUnknown,
                JobStop::ControlOutcomeUnknown {
                    step_id: step_id.clone(),
                    reason: request.failure_reason.clone(),
                },
                vec![
                    (id("outcome")?, "outcomeUnknown".into()),
                    (id("reason")?, request.failure_reason.clone()),
                ],
                vec![
                    ("outcome", "outcomeUnknown".into()),
                    ("reason", request.failure_reason.clone()),
                ],
            );
            if let Err(error) = res {
                job.pending = Some(Pending::Control {
                    request_id: expected,
                    request: asked,
                    transaction,
                });
                return Err(error);
            }
            return Ok(());
        }

        let evidence = evidence.expect("accepted control validated an evidence digest");
        let receipt = ActionReceiptSummary {
            job_id: transaction.job_id().to_owned(),
            plan_id: transaction.plan_id().to_owned(),
            step_id,
            action_id: String::new(),
            attempt_id: transaction.attempt_id().to_owned(),
            permit_id: transaction.permit_id().to_owned(),
            disposition: "semanticSuccess".into(),
            evidence_sha256: evidence.as_bytes().to_vec(),
            facts: request.facts.clone(),
            ..ActionReceiptSummary::default()
        };
        let checkpoint = record_and_checkpoint_receipt(job, transaction, receipt, now_epoch_ms)?;

        if job.cancellation_requested {
            finish_queued_cancellation(job, now_epoch_ms, checkpoint)
        } else {
            advance(job, envelope, now_epoch_ms, checkpoint)
        }
    }

    /// Cancels a job, if cancelling is still safe.
    pub fn cancel(
        &mut self,
        job_id: &str,
        now_epoch_ms: u64,
    ) -> Result<CancellationDisposition, JobError> {
        let job = self.jobs.get_mut(job_id).ok_or(JobError::UnknownJob)?;
        if job.state == JobState::OutcomeUnknown {
            return Ok(CancellationDisposition::OutcomeUnknown);
        }
        if job.state.is_terminal() {
            return Ok(CancellationDisposition::AlreadyTerminal);
        }
        if matches!(job.state, JobState::Reconciling | JobState::Postflight) {
            return Err(JobError::CancelWouldHideAnUnresolvedEffect);
        }
        let digest = job.journal.append(
            JournalRecordKind::CancellationRequested,
            now_epoch_ms,
            1,
            id(job_id)?,
            Vec::new(),
        )?;
        job.cancellation_requested = true;

        if job.in_flight.is_some()
            || matches!(
                job.pending,
                Some(Pending::Dispatch { .. } | Pending::Control { .. })
            )
            || matches!(
                job.state,
                JobState::StepIntentDurable | JobState::Dispatching
            )
        {
            job.publish(JobEventKind::StateChanged, now_epoch_ms, digest, |event| {
                event.facts.push(KeyValue {
                    key: "cancellation".into(),
                    value: "queued-at-safe-boundary".into(),
                });
            });
            return Ok(CancellationDisposition::QueuedAtSafeBoundary);
        }

        conclude_cancellation(job, now_epoch_ms, digest, "cancelled before any permit")?;
        Ok(CancellationDisposition::CancelledSafe)
    }
}
