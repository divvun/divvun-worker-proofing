{{/*
Expand the name of the chart.
*/}}
{{- define "divvun-worker-proofing.name" -}}
{{- default .Chart.Name .Values.nameOverride | trunc 63 | trimSuffix "-" }}
{{- end }}

{{/*
Create a default fully qualified app name.
We truncate at 63 chars because some Kubernetes name fields are limited to this (by the DNS naming spec).
If release name contains chart name it will be used as a full name.
*/}}
{{- define "divvun-worker-proofing.fullname" -}}
{{- if .Values.fullnameOverride }}
{{- .Values.fullnameOverride | trunc 63 | trimSuffix "-" }}
{{- else }}
{{- $name := default .Chart.Name .Values.nameOverride }}
{{- if contains $name .Release.Name }}
{{- .Release.Name | trunc 63 | trimSuffix "-" }}
{{- else }}
{{- printf "%s-%s" .Release.Name $name | trunc 63 | trimSuffix "-" }}
{{- end }}
{{- end }}
{{- end }}

{{/*
Create chart name and version as used by the chart label.
*/}}
{{- define "divvun-worker-proofing.chart" -}}
{{- printf "%s-%s" .Chart.Name .Chart.Version | replace "+" "_" | trunc 63 | trimSuffix "-" }}
{{- end }}

{{/*
Common labels
*/}}
{{- define "divvun-worker-proofing.labels" -}}
helm.sh/chart: {{ include "divvun-worker-proofing.chart" . }}
{{ include "divvun-worker-proofing.selectorLabels" . }}
{{- if .Chart.AppVersion }}
app.kubernetes.io/version: {{ .Chart.AppVersion | quote }}
{{- end }}
app.kubernetes.io/managed-by: {{ .Release.Service }}
{{- end }}

{{/*
Selector labels
*/}}
{{- define "divvun-worker-proofing.selectorLabels" -}}
app.kubernetes.io/name: {{ include "divvun-worker-proofing.name" . }}
app.kubernetes.io/instance: {{ .Release.Name }}
{{- end }}

{{/*
The image of both containers.
*/}}
{{- define "divvun-worker-proofing.image" -}}
{{- with .Values.image.digest }}
{{- if not (regexMatch "^sha256:[0-9a-f]{64}$" .) }}
{{- fail (printf "image.digest must be sha256: and 64 hex digits, not %q" .) }}
{{- end }}
{{- $.Values.image.repository }}@{{ . }}
{{- else }}
{{- .Values.image.repository }}:{{ .Values.image.tag | default .Chart.AppVersion }}
{{- end }}
{{- end }}

{{/*
The Pahkat package of the proofing bundle the worker serves, without the
server's one repository, main, which every package is in.
*/}}
{{- define "divvun-worker-proofing.package" -}}
{{- $package := required "proofing.package is required, such as proofing-sme" .Values.proofing.package }}
{{- if contains "/" $package }}
{{- fail (printf "proofing.package is the package's name without main/, not %q" $package) }}
{{- end }}
{{- $package }}
{{- end }}

{{/*
The language tag the bundle's file is named for.
*/}}
{{- define "divvun-worker-proofing.tag" -}}
{{- required "proofing.tag is required, such as se" .Values.proofing.tag }}
{{- end }}

{{/*
The channel the init container installs the package from.
*/}}
{{- define "divvun-worker-proofing.channel" -}}
{{- $channel := .Values.proofing.channel }}
{{- if not (has $channel (list "stable" "testing" "dev")) }}
{{- fail (printf "proofing.channel must be stable, testing or dev, not %q" $channel) }}
{{- end }}
{{- $channel }}
{{- end }}

{{/*
The ConfigMap pahkat-k8s keeps for the package and channel (k8s.configmap),
which Reloader watches to restart the worker when the channel offers another
release.
*/}}
{{- define "divvun-worker-proofing.configmap" -}}
pahkat.main.{{ include "divvun-worker-proofing.package" . }}.{{ include "divvun-worker-proofing.channel" . }}
{{- end }}
